//! `xtask hash-manifest [--check]`: SHA-256 of the files that pin a reproducible build
//! (lockfiles, resource.lock, schemas, golden test data). Text files are hashed after CRLF->LF
//! normalisation so the digest does not depend on git `core.autocrlf`.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const MANIFEST: &str = "docs/release/hash-manifest.json";

/// Fixed list + directories (non-recursive, sorted). Keep in sync with docs/release/reproducible-build.md.
pub const FILES: &[&str] = &[
    "Cargo.lock",
    "apps/desktop/src-tauri/Cargo.lock",
    "resource.lock",
    "testdata/ocr_golden.json",
    "testdata/ocr_subset.json",
    "testdata/ocr_replay_golden/manifest.json",
    "testdata/ocr_replay_golden/startup_todays_supplies.png",
    "testdata/template_fixtures/manifest.json",
    "testdata/fault_runs/startup_fail_trace.json",
];
pub const DIRS: &[&str] = &["schemas"];
const TEXT_EXT: &[&str] = &["json", "lock", "toml", "md", "txt", "rs", "jsonl"];

pub fn digest(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let is_text = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| TEXT_EXT.contains(&e))
        || path.file_name().and_then(|n| n.to_str()) == Some("Cargo.lock");
    let data = if is_text {
        String::from_utf8_lossy(&bytes)
            .replace("\r\n", "\n")
            .into_bytes()
    } else {
        bytes
    };
    Ok(hex::encode(Sha256::digest(&data)))
}

pub fn compute(root: &Path) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for f in FILES {
        let p = root.join(f);
        if !p.is_file() {
            bail!("required manifest file missing: {f} ({})", p.display());
        }
        out.insert((*f).to_string(), digest(&p)?);
    }
    for d in DIRS {
        let mut entries: Vec<_> = std::fs::read_dir(root.join(d))
            .with_context(|| format!("read dir {d}"))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_file())
            .collect();
        entries.sort();
        for p in entries {
            let rel = format!(
                "{d}/{}",
                p.file_name().and_then(|n| n.to_str()).unwrap_or_default()
            );
            out.insert(rel, digest(&p)?);
        }
    }
    Ok(out)
}

pub fn run(root: &Path, check: bool) -> Result<()> {
    let now = compute(root)?;
    let path = root.join(MANIFEST);
    if check {
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("missing {MANIFEST}; run without --check"))?;
        let v: Value = serde_json::from_str(&text)?;
        let pinned: BTreeMap<String, String> = serde_json::from_value(v["files"].clone())?;
        let mut diffs = Vec::new();
        for (k, h) in &pinned {
            match now.get(k) {
                Some(n) if n == h => {}
                Some(_) => diffs.push(format!("changed: {k}")),
                None => diffs.push(format!("missing: {k}")),
            }
        }
        for k in now.keys().filter(|k| !pinned.contains_key(*k)) {
            diffs.push(format!("unpinned: {k}"));
        }
        if !diffs.is_empty() {
            bail!(
                "hash manifest out of date ({}):\n  {}",
                diffs.len(),
                diffs.join("\n  ")
            );
        }
        println!("HASH_MANIFEST ok ({} files)", now.len());
        return Ok(());
    }
    let doc = json!({
        "schema": "maa-rs/hash-manifest/1",
        "algorithm": "sha256; text files CRLF->LF normalised before hashing",
        "pins": {
            "onnxruntime": "1.31.0 (ort =2.0.0-rc.15, download-binaries, CPU execution provider only)",
            "opencv": "=0.102.0 crate (opencv_world510 on Windows)",
            "resource": "see resource.lock (pinned upstream commit; never track upstream HEAD)"
        },
        "files": now,
    });
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(&doc)? + "\n")?;
    println!(
        "wrote {MANIFEST} ({} files)",
        doc["files"].as_object().map_or(0, |m| m.len())
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_digest_ignores_line_endings_binary_does_not() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.json"), "{\r\n}\r\n").unwrap();
        std::fs::write(d.path().join("b.json"), "{\n}\n").unwrap();
        assert_eq!(
            digest(&d.path().join("a.json")).unwrap(),
            digest(&d.path().join("b.json")).unwrap()
        );
        std::fs::write(d.path().join("a.png"), b"\r\n").unwrap();
        std::fs::write(d.path().join("b.png"), b"\n").unwrap();
        assert_ne!(
            digest(&d.path().join("a.png")).unwrap(),
            digest(&d.path().join("b.png")).unwrap()
        );
    }

    #[test]
    fn compute_fails_when_required_file_is_missing() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("schemas")).unwrap();
        let err = compute(d.path()).unwrap_err();
        assert!(
            err.to_string().contains("required manifest file missing"),
            "unexpected error: {err}"
        );
    }
}
