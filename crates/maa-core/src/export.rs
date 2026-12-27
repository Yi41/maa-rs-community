//! Redacted, screenshot-free diagnostic bundle export.
use crate::CoreService;
use maa_types::redact;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

impl CoreService {
    pub fn export_diagnostic_bundle(
        &self,
        run_id: Option<&str>,
        out: Option<&str>,
    ) -> Result<Value, &'static str> {
        let selected = self
            .trace_runs(Some(100))
            .into_iter()
            .find(|r| run_id.is_none_or(|id| id == r.run_id))
            .ok_or("run_not_found")?;
        if run_id.is_none_or(|id| id == selected.run_id) && selected.run_id.is_empty() {
            return Err("run_not_found");
        }
        let selected_run_id = selected.run_id.clone();
        let query = self
            .trace_query_page(Some(&selected_run_id), None, None, None, Some(2000), false)
            .map_err(|_| "trace_query_failed")?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "clock")?
            .as_millis();
        let (canon_base, parent) = resolve_diagnostic_parent(&self.state_dir(), out)?;
        let safe_run: String = selected
            .run_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(100)
            .collect();
        let dir = parent.join(format!(
            "diagnostic-{}-{now}",
            if safe_run.is_empty() {
                "run"
            } else {
                &safe_run
            }
        ));
        fs::create_dir_all(&dir).map_err(|_| "diagnostic_output_unwritable")?;
        let canon_dir = fs::canonicalize(&dir).map_err(|_| "diagnostic_output_unwritable")?;
        if !canon_dir.starts_with(&canon_base) {
            return Err("diagnostic_output_outside_state_dir");
        }
        let result = (|| -> Result<Value, &'static str> {
            let mut files = Vec::new();
            let write_json =
                |name: &str, value: &Value, files: &mut Vec<PathBuf>| -> Result<(), &'static str> {
                    let safe = redact::redact_value(value);
                    let text =
                        serde_json::to_string_pretty(&safe).map_err(|_| "diagnostic_serialize")?;
                    write_file(&dir, name, text.as_bytes(), files)
                };

            write_json(
                "status.json",
                &json!({"core": self.status(), "control": self.control_status()?}),
                &mut files,
            )?;
            write_json(
                "trace.query.json",
                &serde_json::to_value(&query).map_err(|_| "diagnostic_serialize")?,
                &mut files,
            )?;
            write_json(
                "diagnostic_summary.json",
                &json!({"diagnostic": query.diagnostic, "failure": query.failure}),
                &mut files,
            )?;
            write_json(
                "policy_decisions.json",
                &serde_json::to_value(self.policy.status(256))
                    .map_err(|_| "diagnostic_serialize")?,
                &mut files,
            )?;
            let resources =
                json!({"resource": self.resource_info(), "validation": self.validation()});
            write_json("resource_hashes.json", &resources, &mut files)?;
            let schemas = maa_schema::generate_all();
            write_json(
                "schema.json",
                &serde_json::to_value(schemas).map_err(|_| "diagnostic_serialize")?,
                &mut files,
            )?;

            let trace_out = dir.join("trace.jsonl");
            let mut dst =
                fs::File::create(&trace_out).map_err(|_| "diagnostic_output_unwritable")?;
            if let Some(trace_path) = selected
                .trace_file
                .as_deref()
                .filter(|p| Path::new(p).is_file())
            {
                let source = fs::File::open(trace_path).map_err(|_| "diagnostic_trace_read")?;
                for line in BufReader::new(source).lines() {
                    let line = line.map_err(|_| "diagnostic_trace_read")?;
                    if line.trim().is_empty() {
                        continue;
                    }
                    let safe = serde_json::from_str::<Value>(&line)
                        .map(|v| {
                            serde_json::to_string(&redact::redact_value(&v))
                                .unwrap_or_else(|_| "{}".into())
                        })
                        .unwrap_or_else(|_| redact::redact_text(&line));
                    writeln!(dst, "{safe}").map_err(|_| "diagnostic_output_unwritable")?;
                }
            } else {
                let mut write_rows =
                    |rows: &[maa_types::trace::NodeTrace]| -> Result<(), &'static str> {
                        for row in rows {
                            let mut value =
                                serde_json::to_value(row).map_err(|_| "diagnostic_serialize")?;
                            value = redact::redact_value(&value);
                            writeln!(
                                dst,
                                "{}",
                                serde_json::to_string(&value)
                                    .map_err(|_| "diagnostic_serialize")?
                            )
                            .map_err(|_| "diagnostic_output_unwritable")?;
                        }
                        Ok(())
                    };
                write_rows(&query.traces)?;
                let mut has_more = query
                    .query
                    .get("has_more")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let mut cursor = query.query.get("next_since_seq").and_then(Value::as_u64);
                while has_more {
                    let Some(since_seq) = cursor else {
                        break;
                    };
                    let page = self
                        .trace_query_page(
                            Some(&selected_run_id),
                            None,
                            None,
                            Some(since_seq),
                            Some(2000),
                            false,
                        )
                        .map_err(|_| "trace_query_failed")?;
                    write_rows(&page.traces)?;
                    has_more = page
                        .query
                        .get("has_more")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let next_cursor = page.query.get("next_since_seq").and_then(Value::as_u64);
                    if next_cursor.is_none_or(|n| n <= since_seq) {
                        break;
                    }
                    cursor = next_cursor;
                }
            }
            drop(dst);
            files.push(trace_out);

            let logs = self.log_query(None, None, Some(500));
            let log_text = logs
                .into_iter()
                .map(|l| {
                    format!(
                        "#{} {} [{}] {} {}",
                        l.seq,
                        l.ts,
                        l.level,
                        l.target,
                        redact::redact_text(&l.message)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            write_file(&dir, "logs-summary.txt", log_text.as_bytes(), &mut files)?;
            let roi = json!({"failure": query.failure, "note": "ROI coordinates/scores/OCR only; no screenshot pixels copied"});
            write_json("roi-evidence.json", &roi, &mut files)?;
            write_file(&dir, "README.txt", b"MAA-RS redacted diagnostic bundle\nNo discovery, bearer token, write key, lease id, or screenshot pixels.\nSensitive values in JSON/log records are replaced with [REDACTED].\nThe source trace.jsonl is never modified.\n", &mut files)?;

            let mut manifest = BTreeMap::new();
            for path in &files {
                let bytes = fs::read(path).map_err(|_| "diagnostic_output_read")?;
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .ok_or("diagnostic_output_name")?;
                manifest.insert(name.to_string(), format!("{:x}", Sha256::digest(&bytes)));
            }
            let manifest_value =
                serde_json::to_value(&manifest).map_err(|_| "diagnostic_serialize")?;
            write_json("manifest.json", &manifest_value, &mut files)?;
            Ok(json!({
                "schema_version": 1,
                "bundle_dir": dir,
                "run_id": selected.run_id,
                "file_count": files.len(),
                "redacted": true,
                "screenshot_pixels_included": false,
                "manifest": manifest,
            }))
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&dir);
        }
        result
    }
}

fn resolve_diagnostic_parent(
    state_dir: &Path,
    out: Option<&str>,
) -> Result<(PathBuf, PathBuf), &'static str> {
    let base_root = state_dir.join("diagnostics");
    fs::create_dir_all(&base_root).map_err(|_| "diagnostic_output_unwritable")?;
    let canon_base = fs::canonicalize(&base_root).map_err(|_| "diagnostic_output_unwritable")?;
    let Some(raw) = out else {
        return Ok((canon_base.clone(), canon_base));
    };
    if raw.trim().is_empty() || raw.contains('\0') {
        return Err("diagnostic_output_outside_state_dir");
    }
    let req = Path::new(raw);
    if req.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("diagnostic_output_outside_state_dir");
    }
    if req.is_relative()
        && req
            .components()
            .any(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
    {
        return Err("diagnostic_output_outside_state_dir");
    }
    let candidate = if req.is_absolute() {
        req.to_path_buf()
    } else {
        canon_base.join(req)
    };
    if candidate.exists() && !candidate.is_dir() {
        return Err("diagnostic_output_not_directory");
    }
    let mut existing = candidate.as_path();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            return Err("diagnostic_output_outside_state_dir");
        };
        tail.push(name.to_os_string());
        existing = existing
            .parent()
            .ok_or("diagnostic_output_outside_state_dir")?;
    }
    let canon_anc =
        fs::canonicalize(existing).map_err(|_| "diagnostic_output_outside_state_dir")?;
    if !canon_anc.starts_with(&canon_base) {
        return Err("diagnostic_output_outside_state_dir");
    }
    let mut parent = canon_anc;
    for part in tail.into_iter().rev() {
        parent.push(part);
    }
    Ok((canon_base, parent))
}

fn write_file(
    dir: &Path,
    name: &str,
    bytes: &[u8],
    files: &mut Vec<PathBuf>,
) -> Result<(), &'static str> {
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err("invalid_diagnostic_filename");
    }
    let path = dir.join(name);
    fs::write(&path, bytes).map_err(|_| "diagnostic_output_unwritable")?;
    files.push(path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_diagnostic_parent_confines_output_to_state_diagnostics_dir() {
        let state = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_new = outside.path().join("should-not-be-created");

        assert_eq!(
            resolve_diagnostic_parent(state.path(), Some(&outside.path().display().to_string())),
            Err("diagnostic_output_outside_state_dir")
        );
        assert_eq!(
            resolve_diagnostic_parent(state.path(), Some(&outside_new.display().to_string())),
            Err("diagnostic_output_outside_state_dir")
        );
        assert!(!outside_new.exists());
        assert_eq!(
            resolve_diagnostic_parent(state.path(), Some("../escape")),
            Err("diagnostic_output_outside_state_dir")
        );
        assert_eq!(
            resolve_diagnostic_parent(state.path(), Some("sub/../../escape")),
            Err("diagnostic_output_outside_state_dir")
        );
        assert_eq!(
            resolve_diagnostic_parent(state.path(), Some("")),
            Err("diagnostic_output_outside_state_dir")
        );

        let (base, default_parent) = resolve_diagnostic_parent(state.path(), None).unwrap();
        assert_eq!(default_parent, base);

        let (base2, rel_parent) =
            resolve_diagnostic_parent(state.path(), Some("nested/sub")).unwrap();
        assert!(rel_parent.starts_with(&base2));

        let inside_abs = base2.join("abs-sub");
        let (base3, abs_parent) =
            resolve_diagnostic_parent(state.path(), Some(&inside_abs.display().to_string()))
                .unwrap();
        assert!(abs_parent.starts_with(&base3));
    }

    fn new_export_test_core() -> (
        std::sync::Arc<CoreService>,
        tempfile::TempDir,
        tempfile::TempDir,
    ) {
        let res_dir = tempfile::tempdir().unwrap();
        let root = res_dir.path();
        std::fs::create_dir_all(root.join("tasks")).unwrap();
        std::fs::create_dir_all(root.join("template")).unwrap();
        std::fs::write(root.join("tasks/tasks.json"), "{}").unwrap();
        let ocr = root.join("PaddleOCR");
        std::fs::create_dir_all(ocr.join("det")).unwrap();
        std::fs::create_dir_all(ocr.join("rec")).unwrap();
        std::fs::write(ocr.join("det/inference.onnx"), b"x").unwrap();
        std::fs::write(ocr.join("det/version.txt"), "d\n").unwrap();
        std::fs::write(ocr.join("rec/inference.onnx"), b"x").unwrap();
        std::fs::write(ocr.join("rec/keys.txt"), "a\n").unwrap();
        std::fs::write(ocr.join("rec/version.txt"), "r\n").unwrap();
        std::fs::write(root.join("ocr_config.json"), "{}\n").unwrap();
        let report = maa_resource::validate(root, maa_resource::ClientVariant::Cn, None);
        let set =
            maa_resource::ResourceSet::load(root, maa_resource::ClientVariant::Cn, None).unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let mut cfg = maa_types::config::CoreConfig::default();
        cfg.trace.trace_dir = Some(state_dir.path().display().to_string());
        cfg.ocr.preload = false;
        let core = CoreService::new(cfg, set, report, None);
        (core, res_dir, state_dir)
    }

    #[test]
    fn export_diagnostic_bundle_paginates_memory_fallback_past_2000_rows() {
        let (core, _res, _state) = new_export_test_core();
        let parsed: maa_types::trace::TraceQueryResult = serde_json::from_str(include_str!(
            "../../../testdata/fault_runs/startup_fail_trace.json"
        ))
        .unwrap();
        let mut summary = parsed.run_summary.unwrap();
        summary.run_id = "run-mem-2050".into();
        summary.trace_file = None;
        summary.trace_count = 2050;
        let template_row = parsed.traces[0].clone();
        {
            let mut inner = core.inner.lock().unwrap();
            for seq in 1..=2050u64 {
                let mut row = template_row.clone();
                row.run_id = summary.run_id.clone();
                row.seq = seq;
                inner.traces.push_back(row);
            }
            inner.record_run(summary);
        }
        let bundle = core.export_diagnostic_bundle(None, None).unwrap();
        assert_eq!(bundle["run_id"], "run-mem-2050");
        let dir = PathBuf::from(bundle["bundle_dir"].as_str().unwrap());
        let lines = fs::read_to_string(dir.join("trace.jsonl"))
            .unwrap()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .count();
        assert_eq!(lines, 2050);
    }

    #[test]
    fn export_diagnostic_bundle_cleans_up_dir_on_mid_export_failure() {
        let (core, _res, state) = new_export_test_core();
        let parsed: maa_types::trace::TraceQueryResult = serde_json::from_str(include_str!(
            "../../../testdata/fault_runs/startup_fail_trace.json"
        ))
        .unwrap();
        let mut summary = parsed.run_summary.unwrap();
        summary.run_id = "run-cleanup".into();
        summary.trace_file = None;
        {
            let mut inner = core.inner.lock().unwrap();
            inner.record_run(summary);
        }
        let _adm = core.admission.0.lock().unwrap();
        let err = core.export_diagnostic_bundle(Some("run-cleanup"), None);
        assert_eq!(err, Err("busy"));
        let diag_root = state.path().join("diagnostics");
        let leftovers: Vec<_> = fs::read_dir(&diag_root)
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert!(
            leftovers.is_empty(),
            "leftover diagnostic dir: {leftovers:?}"
        );
    }
}
