mod diag_bundle;
mod hash_manifest;
mod m2_coverage;
mod ocr_golden;
mod replay_cmd;
mod startup_coverage;

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use maa_resource::{ClientVariant, ResourceLock};
use sha2::{Digest, Sha256};

#[derive(Parser)]
#[command(
    name = "xtask",
    about = "maa-rs workspace tasks (schemas, resource validation, OCR fixtures)"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Generate (or --check) JSON Schemas into schemas/
    Schemas {
        #[arg(long)]
        check: bool,
    },
    /// Validate a MAA resource/ directory (read-only)
    ValidateResource {
        #[arg(long)]
        resource: Option<PathBuf>,
        #[arg(long, default_value = "CN")]
        variant: String,
        #[arg(long)]
        lock: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Freeze the OCR test subset list from MaaTestSet
    OcrFixtures {
        #[arg(long)]
        testset: Option<PathBuf>,
        #[arg(long, default_value_t = 24)]
        limit: usize,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Evaluate PP-OCR line recognition against a frozen golden file
    OcrEval {
        #[arg(long)]
        testset: Option<PathBuf>,
        #[arg(long)]
        golden: Option<PathBuf>,
    },
    /// Scan the upstream StartUp ProcessTask closure and classify every algorithm/action/field (M1-A0)
    StartupCoverage {
        #[arg(long)]
        resource: Option<PathBuf>,
        #[arg(long, default_value = "CN")]
        variant: String,
        #[arg(long)]
        lock: Option<PathBuf>,
        /// Print JSON report to stdout instead of a human summary
        #[arg(long)]
        json: bool,
        /// Write the Markdown report to this path
        #[arg(long)]
        out: Option<PathBuf>,
        /// Verify that the Markdown file at --out (or the default docs path) equals a fresh render
        #[arg(long)]
        check: bool,
    },
    /// Scan the daily task resources (Fight/Recruit/Infrast/Mall/Mission/Award) and classify gaps (M2)
    M2Coverage {
        #[arg(long)]
        resource: Option<PathBuf>,
        #[arg(long, default_value = "CN")]
        variant: String,
        #[arg(long)]
        lock: Option<PathBuf>,
        /// Print JSON report to stdout instead of a human summary
        #[arg(long)]
        json: bool,
        /// Write the Markdown report to this path
        #[arg(long)]
        out: Option<PathBuf>,
        /// Verify that the Markdown file at --out (or the default docs path) equals a fresh render
        #[arg(long)]
        check: bool,
    },
    /// Offline deterministic replay of a recorded run against recorded frames (no device),
    /// or `--lint-only` structural checks for traces without frames. Exit 1 on divergence.
    Replay {
        /// runs/<run_id>/trace.jsonl, or a trace.query JSON (e.g. testdata/fault_runs/*.json)
        #[arg(long)]
        trace: PathBuf,
        /// Recorded frames dir (default: <state>/frames/<run_id>)
        #[arg(long)]
        frames: Option<PathBuf>,
        #[arg(long)]
        resource: Option<PathBuf>,
        #[arg(long, default_value = "CN")]
        variant: String,
        /// Override task type (default: from the trace)
        #[arg(long)]
        task_type: Option<String>,
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long)]
        lint_only: bool,
        /// Load the frozen PP-OCRv6 engine so OcrDetect nodes replay deterministically
        #[arg(long)]
        ocr: bool,
    },
    /// Verify the committed real-device OCR golden fixture (frame/resource hashes + PP-OCRv6 text/score)
    OcrGolden {
        #[arg(long)]
        golden: Option<PathBuf>,
        #[arg(long)]
        resource: Option<PathBuf>,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Export a redacted diagnostic bundle directory (no frame pixels, no credentials)
    DiagBundle {
        /// daemon state dir (contains runs/ and frames/)
        #[arg(long)]
        state_dir: PathBuf,
        /// Run ids to include (default: the newest --last runs)
        #[arg(long = "run")]
        runs: Vec<String>,
        #[arg(long, default_value_t = 3)]
        last: usize,
        /// Optional exported logs (e.g. `maa rpc log.query '{"limit":500}' > logs.json` converted to JSONL)
        #[arg(long)]
        logs: Option<PathBuf>,
        #[arg(long)]
        out: PathBuf,
    },
    /// Write (or --check) docs/release/hash-manifest.json (lockfiles, schemas, golden data)
    HashManifest {
        #[arg(long)]
        check: bool,
    },
    /// Run full OCR (det+rec) on subset images and dump candidate lines (golden authoring aid)
    OcrProbe {
        #[arg(long)]
        testset: Option<PathBuf>,
        #[arg(long)]
        subset: Option<PathBuf>,
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long, default_value_t = 999)]
        limit: usize,
    },
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives in workspace/xtask")
        .to_path_buf()
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Schemas { check } => cmd_schemas(check),
        Cmd::ValidateResource {
            resource,
            variant,
            lock,
            json,
        } => cmd_validate_resource(resource, &variant, lock, json),
        Cmd::OcrFixtures {
            testset,
            limit,
            out,
        } => cmd_ocr_fixtures(testset, limit, out),
        Cmd::OcrEval { testset, golden } => cmd_ocr_eval(testset, golden),
        Cmd::OcrProbe {
            testset,
            subset,
            out,
            limit,
        } => cmd_ocr_probe(testset, subset, out, limit),
        Cmd::StartupCoverage {
            resource,
            variant,
            lock,
            json,
            out,
            check,
        } => cmd_startup_coverage(resource, &variant, lock, json, out, check),
        Cmd::M2Coverage {
            resource,
            variant,
            lock,
            json,
            out,
            check,
        } => cmd_m2_coverage(resource, &variant, lock, json, out, check),
        Cmd::Replay {
            trace,
            frames,
            resource,
            variant,
            task_type,
            out,
            lint_only,
            ocr,
        } => replay_cmd::run(
            replay_cmd::ReplayArgs {
                trace,
                frames,
                resource,
                variant,
                task_type,
                out,
                lint_only,
                ocr,
            },
            &workspace_root(),
        ),
        Cmd::OcrGolden {
            golden,
            resource,
            out,
        } => ocr_golden::run(
            &workspace_root(),
            golden.as_deref(),
            resource.as_deref(),
            out.as_deref(),
        ),
        Cmd::DiagBundle {
            state_dir,
            runs,
            last,
            logs,
            out,
        } => {
            let runs = if runs.is_empty() {
                diag_bundle::latest_runs(&state_dir, last)?
            } else {
                runs
            };
            let m =
                diag_bundle::build(&state_dir, &runs, &workspace_root(), logs.as_deref(), &out)?;
            println!("{}", serde_json::to_string_pretty(&m)?);
            Ok(())
        }
        Cmd::HashManifest { check } => hash_manifest::run(&workspace_root(), check),
    }
}

fn cmd_ocr_probe(
    testset: Option<PathBuf>,
    subset: Option<PathBuf>,
    out: Option<PathBuf>,
    limit: usize,
) -> Result<()> {
    let root = workspace_root();
    let testset = testset.unwrap_or_else(|| root.join("vendor/MaaTestSet"));
    let subset = subset.unwrap_or_else(|| root.join("testdata/ocr_subset.json"));
    let out = out.unwrap_or_else(|| root.join("testdata/ocr_candidates.json"));
    let resource = root.join("vendor/MaaAssistantArknights/resource");
    let subset_json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&subset)?)?;
    let paths: Vec<String> = subset_json["images"]
        .as_array()
        .context("subset.images missing")?
        .iter()
        .filter_map(|v| v["path"].as_str().map(|s| s.to_string()))
        .collect();
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 4);
    let engine = maa_vision::OcrEngine::load(
        &resource.join("PaddleOCR/det/inference.onnx"),
        &resource.join("PaddleOCR/rec/inference.onnx"),
        &resource.join("PaddleOCR/rec/keys.txt"),
        threads,
    )
    .map_err(|e| anyhow::anyhow!("load OcrEngine: {e}"))?;
    let mut images_out = Vec::new();
    for rel in paths.iter().take(limit) {
        let path = testset.join(rel);
        let img = image::open(&path)?.to_rgba8();
        let (w, h) = img.dimensions();
        let frame = maa_types::frame::Frame::new(rel.clone(), w, h, img.into_raw());
        let started = std::time::Instant::now();
        let res = engine
            .ocr_full(&frame)
            .map_err(|e| anyhow::anyhow!("ocr_full {rel}: {e}"))?;
        println!(
            "{rel}: {} lines in {} ms",
            res.lines.len(),
            started.elapsed().as_millis()
        );
        images_out.push(serde_json::json!({
            "path": rel,
            "width": w,
            "height": h,
            "lines": res.lines.iter().map(|l| serde_json::json!({
                "rect": l.rect.to_array(), "text": l.text, "score": l.score
            })).collect::<Vec<_>>()
        }));
    }
    let doc = serde_json::json!({"schema_version": 1, "images": images_out});
    std::fs::write(&out, format!("{}\n", serde_json::to_string_pretty(&doc)?))?;
    println!("wrote {}", out.display());
    Ok(())
}

fn check_schemas_dir(
    dir: &Path,
    schemas: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<()> {
    let mut diffs = Vec::new();
    for (name, value) in schemas {
        let path = dir.join(name);
        let expected = format!("{}\n", serde_json::to_string_pretty(value)?);
        match std::fs::read_to_string(&path) {
            Ok(actual) if actual.replace("\r\n", "\n") == expected => {}
            Ok(_) => diffs.push(format!("differs: {name}")),
            Err(_) => diffs.push(format!("missing: {name}")),
        }
    }
    if dir.is_dir() {
        let mut extras = Vec::new();
        for entry in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !schemas.contains_key(&name) {
                extras.push(format!("stale: {name}"));
            }
        }
        extras.sort();
        diffs.extend(extras);
    }
    if !diffs.is_empty() {
        bail!(
            "schemas out of date (run `cargo xtask schemas`):\n{}",
            diffs.join("\n")
        );
    }
    Ok(())
}

fn load_optional_lock(explicit: Option<PathBuf>, root: &Path) -> Result<Option<ResourceLock>> {
    match explicit {
        Some(path) => {
            if !path.is_file() {
                bail!("resource lock file not found: {}", path.display());
            }
            Ok(Some(
                ResourceLock::from_path(&path).map_err(anyhow::Error::msg)?,
            ))
        }
        None => {
            let default_path = root.join("resource.lock");
            if default_path.exists() {
                Ok(Some(
                    ResourceLock::from_path(&default_path).map_err(anyhow::Error::msg)?,
                ))
            } else {
                Ok(None)
            }
        }
    }
}

fn cmd_schemas(check: bool) -> Result<()> {
    let root = workspace_root();
    let dir = root.join("schemas");
    let schemas = maa_schema::generate_all();
    if check {
        check_schemas_dir(&dir, &schemas)?;
        println!("schemas OK ({} files)", schemas.len());
        return Ok(());
    }
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    for (name, value) in &schemas {
        let path = dir.join(name);
        let text = format!("{}\n", serde_json::to_string_pretty(value)?);
        std::fs::write(&path, text).with_context(|| format!("write {}", path.display()))?;
    }
    println!("wrote {} schemas to {}", schemas.len(), dir.display());
    Ok(())
}

fn cmd_validate_resource(
    resource: Option<PathBuf>,
    variant: &str,
    lock: Option<PathBuf>,
    json: bool,
) -> Result<()> {
    let root = workspace_root();
    let resource = resource.unwrap_or_else(|| root.join("vendor/MaaAssistantArknights/resource"));
    let lock = load_optional_lock(lock, &root)?;
    let variant = ClientVariant::parse(variant)
        .with_context(|| format!("unknown client variant: {variant}"))?;
    let report = maa_resource::validate(&resource, variant, lock.as_ref());
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "resource: {} (variant {})",
            report.resource_root, report.client_variant
        );
        println!(
            "files={} nodes={} templates={} match_template_nodes={} explicit_refs={} default_refs={}",
            report.stats.task_files,
            report.stats.nodes,
            report.stats.templates,
            report.stats.match_template_nodes,
            report.stats.explicit_template_refs,
            report.stats.default_template_refs
        );
        println!(
            "dynamic_refs={} unresolved_refs(warn)={} missing_default_templates(warn)={}",
            report.stats.dynamic_refs,
            report.stats.unresolved_refs,
            report.stats.missing_default_templates
        );
        println!(
            "ocr: det={:?} rec={:?} digests_checked={}",
            report.ocr.det_version, report.ocr.rec_version, report.ocr.digests_checked
        );
        println!(
            "errors={} warnings={}",
            report.errors.len(),
            report.warnings.len()
        );
        for d in report.errors.iter().take(20) {
            println!("  ERROR [{}] {} ({:?})", d.code, d.message, d.file);
        }
        for d in report.warnings.iter().take(5) {
            println!("  WARN  [{}] {} ({:?})", d.code, d.message, d.file);
        }
    }
    if !report.errors.is_empty() {
        bail!(
            "resource validation failed with {} error(s)",
            report.errors.len()
        );
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let mut h = Sha256::new();
    h.update(&bytes);
    Ok(hex::encode(h.finalize()))
}

fn cmd_ocr_fixtures(testset: Option<PathBuf>, limit: usize, out: Option<PathBuf>) -> Result<()> {
    let root = workspace_root();
    let testset = testset.unwrap_or_else(|| root.join("vendor/MaaTestSet"));
    let out = out.unwrap_or_else(|| root.join("testdata/ocr_subset.json"));
    let lock = ResourceLock::from_path(&root.join("resource.lock")).map_err(anyhow::Error::msg)?;

    let mut images: Vec<(String, String, u32, u32)> = Vec::new();
    for dir in [
        testset.join("depot/screenshots/zh_cn"),
        testset.join("drops/screenshots/zh_cn"),
    ] {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("png") {
                continue;
            }
            let (w, h) = image::image_dimensions(&path)?;
            if (w, h) != (1280, 720) {
                continue;
            }
            let sha = sha256_file(&path)?;
            let rel = path
                .strip_prefix(&testset)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            images.push((sha, rel, w, h));
        }
    }
    images.sort_by(|a, b| a.0.cmp(&b.0));
    images.truncate(limit);

    let json = serde_json::json!({
        "schema_version": 1,
        "selection_rule": "all 1280x720 PNGs under depot/screenshots/zh_cn and drops/screenshots/zh_cn, sorted by file SHA-256 ascending, first N",
        "testset_commit": lock.testset.commit,
        "resource_commit": lock.upstream.commit,
        "limit": limit,
        "images": images.iter().map(|(sha, rel, w, h)| serde_json::json!({
            "path": rel, "sha256": sha, "width": w, "height": h
        })).collect::<Vec<_>>()
    });
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&out, format!("{}\n", serde_json::to_string_pretty(&json)?))?;
    println!("wrote {} images to {}", images.len(), out.display());
    for (sha, rel, _, _) in &images {
        println!("  {}  {}", &sha[..12], rel);
    }
    Ok(())
}

fn cmd_ocr_eval(testset: Option<PathBuf>, golden: Option<PathBuf>) -> Result<()> {
    let root = workspace_root();
    let testset = testset.unwrap_or_else(|| root.join("vendor/MaaTestSet"));
    let golden = golden.unwrap_or_else(|| root.join("testdata/ocr_golden.json"));
    let resource = root.join("vendor/MaaAssistantArknights/resource");
    maa_vision::ocr_eval::run_cli(&resource, &testset, &golden).map_err(|e| anyhow::anyhow!(e))
}

fn cmd_m2_coverage(
    resource: Option<PathBuf>,
    variant: &str,
    lock: Option<PathBuf>,
    json: bool,
    out: Option<PathBuf>,
    check: bool,
) -> Result<()> {
    let root = workspace_root();
    let resource = resource.unwrap_or_else(|| root.join("vendor/MaaAssistantArknights/resource"));
    let lock = load_optional_lock(lock, &root)?;
    let variant = ClientVariant::parse(variant)
        .with_context(|| format!("unknown client variant: {variant}"))?;
    let report = m2_coverage::run_for_workspace(&resource, variant, lock.as_ref())?;
    let markdown = m2_coverage::render_markdown(&report);
    let write_requested = out.is_some();
    let target = out.unwrap_or_else(|| root.join("docs/acceptance/m2-coverage.md"));
    if check {
        let actual = std::fs::read_to_string(&target)
            .with_context(|| format!("read {}", target.display()))?;
        if actual.replace("\r\n", "\n") != markdown {
            bail!(
                "m2 coverage report is stale: {} (run `cargo run -p xtask -- m2-coverage --out docs/acceptance/m2-coverage.md`)",
                target.display()
            );
        }
    } else if write_requested {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&target, &markdown)
            .with_context(|| format!("write {}", target.display()))?;
    }
    m2_coverage::ensure_clean(&report)?;
    if json {
        print!("{}", m2_coverage::report_to_json(&report)?);
    } else {
        println!(
            "m2 coverage: tasks={} unresolved={} unclassified={}",
            report.tasks.len(),
            report.unresolved.len(),
            report.unclassified.len()
        );
        for t in &report.tasks {
            println!(
                "  {}: scanned_nodes={} edges={} gaps={}",
                t.task,
                t.scanned_nodes,
                t.edge_count,
                t.gaps.len()
            );
        }
        if !check && write_requested {
            println!("wrote {}", target.display());
        } else if check {
            println!("m2 coverage report OK: {}", target.display());
        }
    }
    Ok(())
}

fn cmd_startup_coverage(
    resource: Option<PathBuf>,
    variant: &str,
    lock: Option<PathBuf>,
    json: bool,
    out: Option<PathBuf>,
    check: bool,
) -> Result<()> {
    let root = workspace_root();
    let resource = resource.unwrap_or_else(|| root.join("vendor/MaaAssistantArknights/resource"));
    let lock = load_optional_lock(lock, &root)?;
    let variant = ClientVariant::parse(variant)
        .with_context(|| format!("unknown client variant: {variant}"))?;
    let report = startup_coverage::run_for_workspace(&resource, variant, lock.as_ref())?;
    let markdown = startup_coverage::render_markdown(&report);
    let write_requested = out.is_some();
    let target = out.unwrap_or_else(|| root.join("docs/acceptance/startup-coverage.md"));
    if check {
        let actual = std::fs::read_to_string(&target)
            .with_context(|| format!("read {}", target.display()))?;
        if actual.replace("\r\n", "\n") != markdown {
            bail!(
                "startup coverage report is stale: {} (run `cargo run -p xtask -- startup-coverage --out docs/acceptance/startup-coverage.md`)",
                target.display()
            );
        }
    } else if write_requested {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&target, &markdown)
            .with_context(|| format!("write {}", target.display()))?;
    }
    startup_coverage::ensure_clean(&report)?;
    if json {
        print!("{}", startup_coverage::report_to_json(&report)?);
    } else {
        println!(
            "startup coverage: aliases={} executable_nodes={} inherited_bases={} scanned_nodes={} edges={} unresolved={} unclassified_fields={}",
            report.summary.alias_count,
            report.summary.executable_raw_nodes,
            report.summary.inherited_base_nodes,
            report.summary.scanned_raw_nodes,
            report.summary.edge_count,
            report.summary.unresolved_count,
            report.summary.unclassified_field_count
        );
        if !check && write_requested {
            println!("wrote {}", target.display());
        } else if check {
            println!("startup coverage report OK: {}", target.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_optional_lock_rejects_missing_explicit_path() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist.lock");
        let err = load_optional_lock(Some(missing), dir.path()).unwrap_err();
        assert!(
            err.to_string().contains("resource lock file not found"),
            "unexpected error: {err}"
        );
        // Omitting --lock when default resource.lock does not exist stays Ok(None).
        assert!(load_optional_lock(None, dir.path()).unwrap().is_none());
    }

    #[test]
    fn check_schemas_dir_rejects_stale_extra_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut schemas = std::collections::BTreeMap::new();
        schemas.insert("a.schema.json".to_string(), serde_json::json!({"ok": true}));
        let expected = format!(
            "{}\n",
            serde_json::to_string_pretty(&schemas["a.schema.json"]).unwrap()
        );
        std::fs::write(dir.path().join("a.schema.json"), &expected).unwrap();

        check_schemas_dir(dir.path(), &schemas).unwrap();

        std::fs::write(dir.path().join("stale.schema.json"), "{}\n").unwrap();
        let err = check_schemas_dir(dir.path(), &schemas).unwrap_err();
        assert!(
            err.to_string().contains("stale: stale.schema.json"),
            "expected stale file error, got: {err}"
        );
    }
}
