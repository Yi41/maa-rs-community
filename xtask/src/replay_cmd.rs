//! `xtask replay`: offline deterministic replay of a recorded run, or `--lint-only` structural
//! checks for traces without frames (frozen fault fixtures). Never touches a device.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use maa_replay::{
    capture_order, diff, lint, load_frames, read_trace_jsonl, replay_with_recorded, ReplaySpec,
};
use maa_resource::{ClientVariant, ResourceSet};
use maa_types::trace::NodeTrace;
use maa_vision::{OcrEngine, TemplateLibrary};

pub struct ReplayArgs {
    pub trace: PathBuf,
    pub frames: Option<PathBuf>,
    pub resource: Option<PathBuf>,
    pub variant: String,
    pub task_type: Option<String>,
    pub out: Option<PathBuf>,
    pub lint_only: bool,
    pub ocr: bool,
}

/// Accepts `trace.jsonl` or a `trace.query` JSON result (e.g. testdata/fault_runs/*.json).
fn load_traces(path: &Path) -> Result<Vec<NodeTrace>> {
    if path.extension().and_then(|e| e.to_str()) == Some("json") {
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path)?)
            .with_context(|| format!("parse {}", path.display()))?;
        return serde_json::from_value(v["traces"].clone()).context("`traces` array");
    }
    read_trace_jsonl(path).map_err(|e| anyhow!(e))
}

/// `<state>/runs/<run>/trace.jsonl` -> `<state>/frames/<run>`.
fn default_frames_dir(trace: &Path, run_id: &str) -> Option<PathBuf> {
    maa_replay::validate_path_segment(run_id, "run_id").ok()?;
    let state = trace.parent()?.parent()?.parent()?;
    Some(state.join("frames").join(run_id))
}

pub fn run(a: ReplayArgs, workspace: &Path) -> Result<()> {
    let traces = load_traces(&a.trace)?;
    if traces.is_empty() {
        bail!("no traces in {}", a.trace.display());
    }
    let issues = lint(&traces);
    let lint_errors = issues.iter().filter(|i| i.severity == "error").count();
    if a.lint_only {
        let report = serde_json::json!({"schema": "maa-rs/trace-lint/1", "traces": traces.len(), "errors": lint_errors, "issues": issues});
        emit(&report, a.out.as_deref())?;
        if lint_errors > 0 {
            bail!("{lint_errors} lint error(s)");
        }
        return Ok(());
    }
    let run_id = traces[0].run_id.clone();
    let task_type = a
        .task_type
        .clone()
        .unwrap_or_else(|| traces[0].task_type.clone());
    let frames_dir = match a.frames.clone() {
        Some(dir) => dir,
        None => {
            maa_replay::validate_path_segment(&run_id, "run_id").map_err(|e| anyhow!(e))?;
            default_frames_dir(&a.trace, &run_id).ok_or_else(|| anyhow!("pass --frames <dir>"))?
        }
    };
    let root = a
        .resource
        .clone()
        .unwrap_or_else(|| workspace.join("vendor/MaaAssistantArknights/resource"));
    let variant =
        ClientVariant::parse(&a.variant).ok_or_else(|| anyhow!("unknown variant {}", a.variant))?;
    let resources = ResourceSet::load(&root, variant, None)
        .map_err(|e| anyhow!("resource load failed: {}", e.message))?;
    let templates = TemplateLibrary::new();
    let ocr_engine = if a.ocr {
        let assets = resources
            .ocr
            .as_ref()
            .ok_or_else(|| anyhow!("--ocr requested but resource has no OCR assets"))?;
        Some(
            OcrEngine::load(&assets.det_model, &assets.rec_model, &assets.rec_keys, 1)
                .map_err(|e| anyhow!("OCR engine load failed: {}", e.message))?,
        )
    } else {
        None
    };
    let frames = load_frames(&frames_dir, &capture_order(&traces)).map_err(|e| anyhow!(e))?;
    eprintln!(
        "replaying {} traces of {run_id} ({task_type}) with {} recorded frames; device actions are recorded, never sent; ocr={}",
        traces.len(),
        frames.len(),
        if a.ocr { "pp-ocrv6" } else { "none" }
    );
    // OCR nodes need the OCR engine; without it they diverge explicitly instead of guessing.
    let result = replay_with_recorded(
        &ReplaySpec {
            resources: &resources,
            templates: &templates,
            ocr: ocr_engine.as_ref(),
            task_type: &task_type,
            chain: &traces[0].chain,
            run_id: &run_id,
            task_id: traces[0].task_id,
            max_steps: traces.len() + 16,
        },
        frames,
        &traces,
    );
    let report = diff(&traces, &result.traces);
    let out = serde_json::json!({
        "diff": report,
        "lint": issues,
        "replay": {"traces": result.traces.len(), "status": format!("{:?}", result.outcome.status),
                   "would_click": result.clicks.len(), "would_swipe": result.swipes, "frames_left": result.frames_left,
                   "unknown_actions": result.unknown_actions},
        "limits": if a.ocr {
            serde_json::json!([])
        } else {
            serde_json::json!(["OCR nodes are replayed without an OCR engine (ocr=None) and will diverge if the run used OCR; pass --ocr to load the frozen PP-OCRv6 engine"])
        },
    });
    emit(&out, a.out.as_deref())?;
    if !report.identical {
        bail!(
            "replay diverged at index {:?}",
            report.first_divergence.map(|d| d.index)
        );
    }
    Ok(())
}

fn emit(v: &serde_json::Value, out: Option<&Path>) -> Result<()> {
    let text = serde_json::to_string_pretty(v)?;
    match out {
        Some(p) => std::fs::write(p, text + "\n").with_context(|| format!("write {}", p.display())),
        None => {
            println!("{text}");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_frames_dir_rejects_traversal_run_id() {
        let trace = PathBuf::from("state")
            .join("runs")
            .join("run-1")
            .join("trace.jsonl");
        assert!(default_frames_dir(&trace, "run-1").is_some());
        for bad in ["", ".", "..", "../escape", "a/b", r"a\b", "C:foo"] {
            assert!(
                default_frames_dir(&trace, bad).is_none(),
                "must reject {bad:?}"
            );
        }
    }
}
