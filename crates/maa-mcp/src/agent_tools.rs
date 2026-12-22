//! Read-only `maa_agent_*` tools: account state, plan preview and run diagnosis.
//!
//! They run `maa-agent` in this process over [`ReadOnly`], which lets two daemon methods through
//! and refuses everything else. Planning therefore cannot append a task, grant a policy, take a
//! lease or touch the device, whatever the code behind it does. There is no tool for `run`.

use std::path::{Component, Path, PathBuf};

use maa_agent::diagnose::{diagnose_with_baseline, find_baseline, sanitize, RunEvidence};
use maa_agent::execute::collect_state;
use maa_agent::state::DEFAULT_MAX_AGE_MINUTES;
use maa_agent::{plan, validate, GoalSpec};
use serde_json::{json, Value};

use crate::{Backend, BackendError};

/// Daemon methods the agent tools may use.
const ALLOWED_METHODS: &[&str] = &["trace.runs", "trace.query"];
/// Largest trace file read from the trace directory.
const MAX_TRACE_FILE: u64 = 16 * 1024 * 1024;
/// Output limits, tried in order until the result fits: items per list, characters per text.
const OUTPUT_LIMITS: &[(usize, usize)] = &[(120, 800), (40, 300), (10, 120)];
/// Largest tool result, in bytes of compact JSON.
pub const MAX_OUTPUT_BYTES: usize = 48 * 1024;

struct ReadOnly<'a>(&'a dyn Backend);

impl Backend for ReadOnly<'_> {
    fn call(&self, method: &str, params: Value) -> Result<Value, BackendError> {
        if !ALLOWED_METHODS.contains(&method) || params.get("_control").is_some() {
            return Err(BackendError::policy(
                "agent_tools_read_only",
                format!("`{method}` is not available to the read-only agent tools"),
            ));
        }
        self.0.call(method, params)
    }
}

/// Runs one `maa_agent_*` tool; `None` when `name` is not one of them.
pub(crate) fn call(
    name: &str,
    backend: &dyn Backend,
    trace_dir: Option<&Path>,
    args: &Value,
) -> Option<Result<Value, BackendError>> {
    let backend = ReadOnly(backend);
    let result = match name {
        "maa_agent_state" => state(&backend),
        "maa_agent_plan" => preview(&backend, args),
        "maa_agent_diagnose" => diagnosis(&backend, trace_dir, args),
        _ => return None,
    };
    Some(result.map(limit_output))
}

fn invalid(message: impl Into<String>) -> BackendError {
    BackendError::policy("invalid_arguments", message)
}

fn state(backend: &dyn Backend) -> Result<Value, BackendError> {
    let state = collect_state(backend, DEFAULT_MAX_AGE_MINUTES)?;
    Ok(
        json!({"state": state, "note": "recorded observations only; a fact that is missing here is unknown"}),
    )
}

fn preview(backend: &dyn Backend, args: &Value) -> Result<Value, BackendError> {
    let goal = GoalSpec::parse(&args["goal"].to_string()).map_err(invalid)?;
    let state = collect_state(backend, DEFAULT_MAX_AGE_MINUTES)?;
    let plan = plan(&goal, &state);
    let verdict = validate(&goal, &state, &plan);
    Ok(json!({
        "executed": false,
        "plan_hash": plan.plan_hash,
        "steps": plan.steps,
        "budget": plan.budget,
        "notes": plan.notes,
        "verdict": {"ok": verdict.ok, "violations": verdict.violations, "warnings": verdict.warnings},
        "approval_drafts": verdict.approvals,
        "next": "Preview only. A human reviews the plan, runs any approval draft themselves and starts it with `maa-agent run --approve <plan_hash>`; no tool here can do that.",
    }))
}

fn diagnosis(
    backend: &dyn Backend,
    trace_dir: Option<&Path>,
    args: &Value,
) -> Result<Value, BackendError> {
    let (evidence, baseline) = match (args["run_id"].as_str(), args["trace_file"].as_str()) {
        (Some(id), None) => {
            let ev = RunEvidence::from_daemon(backend, id)?;
            // The comparison is optional; failing to fetch it must not hide the diagnosis.
            let base = find_baseline(backend, &ev).unwrap_or(None);
            (ev, base)
        }
        (None, Some(name)) => (read_trace_file(trace_dir, name)?, None),
        _ => return Err(invalid("pass exactly one of `run_id` and `trace_file`")),
    };
    let d = diagnose_with_baseline(&evidence, baseline.as_ref());
    Ok(json!({"diagnosis": sanitize(&json!(d))}))
}

/// Reads a trace below the directory the operator chose at start. Errors name no local path.
fn read_trace_file(trace_dir: Option<&Path>, name: &str) -> Result<RunEvidence, BackendError> {
    let Some(dir) = trace_dir else {
        return Err(BackendError::policy(
            "trace_dir_not_configured",
            "reading trace files is off; a human must restart maa-mcp with --trace-dir, or use run_id",
        ));
    };
    let denied = || {
        BackendError::policy(
            "trace_file_not_allowed",
            "trace_file must be an existing .json or .jsonl file below the trace directory, at most 16 MiB",
        )
    };
    let relative = Path::new(name);
    let plain = relative
        .components()
        .all(|c| matches!(c, Component::Normal(_)));
    let known_type = relative
        .extension()
        .is_some_and(|e| e == "json" || e == "jsonl");
    if !plain || !known_type {
        return Err(denied());
    }
    let root = dir.canonicalize().map_err(|_| denied())?;
    // `trace.jsonl` pulls in the `run.json` next to it, so both must really be inside.
    let inside = |p: PathBuf| -> Option<PathBuf> {
        let real = p.canonicalize().ok()?;
        let meta = real.metadata().ok()?;
        (real.starts_with(&root) && meta.is_file() && meta.len() <= MAX_TRACE_FILE).then_some(real)
    };
    let file = inside(root.join(relative)).ok_or_else(denied)?;
    let summary = file.with_file_name("run.json");
    if summary.exists() && inside(summary).is_none() {
        return Err(denied());
    }
    RunEvidence::from_path(&file).map_err(|_| {
        BackendError::policy(
            "trace_file_unreadable",
            "the file is not a trace.query result or a trace.jsonl",
        )
    })
}

/// Shortens long lists and texts until the result fits, and says so in `truncated`.
fn limit_output(value: Value) -> Value {
    for (items, chars) in OUTPUT_LIMITS {
        let mut cut = false;
        let mut out = shorten(&value, *items, *chars, &mut cut);
        if out.to_string().len() <= MAX_OUTPUT_BYTES {
            out["truncated"] = json!(cut);
            return out;
        }
    }
    json!({"truncated": true, "error": "result_too_large", "hint": "use maa_trace_query with a small limit"})
}

fn shorten(value: &Value, items: usize, chars: usize, cut: &mut bool) -> Value {
    match value {
        Value::Array(list) => {
            let mut out: Vec<Value> = list
                .iter()
                .take(items)
                .map(|v| shorten(v, items, chars, cut))
                .collect();
            if list.len() > items {
                *cut = true;
                out.push(json!({"omitted_items": list.len() - items}));
            }
            Value::Array(out)
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), shorten(v, items, chars, cut)))
                .collect(),
        ),
        Value::String(s) if s.chars().count() > chars => {
            *cut = true;
            let head: String = s.chars().take(chars).collect();
            Value::String(format!("{head}… [truncated]"))
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Recorder(Mutex<Vec<String>>);
    impl Backend for Recorder {
        fn call(&self, method: &str, _: Value) -> Result<Value, BackendError> {
            self.0.lock().unwrap().push(method.to_string());
            Ok(json!([]))
        }
    }

    #[test]
    fn wrapper_lets_only_trace_reads_through() {
        let inner = Recorder::default();
        let ro = ReadOnly(&inner);
        for method in [
            "task.append",
            "task.start",
            "policy.grant",
            "control.acquire",
            "input.tap",
            "core.screenshot",
            "config.patch",
        ] {
            let e = ro.call(method, json!({})).unwrap_err();
            assert_eq!(e.reason_code(), Some("agent_tools_read_only"), "{method}");
        }
        assert!(ro.call("trace.runs", json!({"_control": {}})).is_err());
        ro.call("trace.runs", json!({})).unwrap();
        assert_eq!(*inner.0.lock().unwrap(), ["trace.runs"]);
    }

    #[test]
    fn output_is_bounded_and_says_so() {
        let small = limit_output(json!({"a": [1, 2]}));
        assert_eq!(small, json!({"a": [1, 2], "truncated": false}));
        let long: Vec<String> = (0..5000)
            .map(|i| format!("{i} {}", "长".repeat(2000)))
            .collect();
        let big = limit_output(json!({"rows": long}));
        assert!(big.to_string().len() <= MAX_OUTPUT_BYTES + 32);
        assert_eq!(big["truncated"], true);
        assert!(big["rows"].as_array().unwrap().last().unwrap()["omitted_items"].is_u64());
    }
}
