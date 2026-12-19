use std::path::Path;

use maa_resource::{validate, ClientVariant, ResourceLock, ResourceSet};
use maa_types::error::MaaCode;

fn write_png(path: &Path, w: u32, h: u32, rgb: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    image::RgbImage::from_raw(w, h, rgb.to_vec())
        .unwrap()
        .save(path)
        .unwrap();
}

/// Minimal valid fixture resource tree: one template, two nodes, dummy OCR files.
fn build_fixture(root: &Path) {
    std::fs::create_dir_all(root.join("tasks")).unwrap();
    std::fs::write(
        root.join("tasks/chain.json"),
        r#"{
          "A": {"algorithm": "MatchTemplate", "template": "t.png", "action": "ClickSelf", "next": ["B"]},
          "B": {"algorithm": "JustReturn", "action": "Stop"}
        }"#,
    )
    .unwrap();
    write_png(
        &root.join("template/t.png"),
        2,
        2,
        &[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0],
    );
    let ocr = root.join("PaddleOCR");
    std::fs::create_dir_all(ocr.join("det")).unwrap();
    std::fs::create_dir_all(ocr.join("rec")).unwrap();
    std::fs::write(ocr.join("det/inference.onnx"), b"fixture-det").unwrap();
    std::fs::write(ocr.join("det/version.txt"), "fixture_det\n").unwrap();
    std::fs::write(ocr.join("rec/inference.onnx"), b"fixture-rec").unwrap();
    std::fs::write(ocr.join("rec/keys.txt"), "a\nb\n").unwrap();
    std::fs::write(ocr.join("rec/version.txt"), "fixture_rec\n").unwrap();
    std::fs::write(
        root.join("ocr_config.json"),
        "{\"equivalence_classes\": []}\n",
    )
    .unwrap();
}

#[test]
fn valid_fixture_loads_with_zero_errors() {
    let dir = tempfile::tempdir().unwrap();
    build_fixture(dir.path());
    let report = validate(dir.path(), ClientVariant::Cn, None);
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
    assert_eq!(report.stats.task_files, 1);
    assert_eq!(report.stats.nodes, 2);
    assert_eq!(report.stats.templates, 1);
    assert_eq!(report.stats.match_template_nodes, 1); // A only; B resolves to JustReturn
    let set = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    assert_eq!(set.nodes.len(), 2);
    assert_eq!(set.resolve_template_paths("t").len(), 1);
    assert_eq!(set.resolve_template_paths("t.png").len(), 1);
    assert!(set.ocr.is_some());
}

#[test]
fn missing_explicit_template_is_error() {
    let dir = tempfile::tempdir().unwrap();
    build_fixture(dir.path());
    std::fs::write(
        dir.path().join("tasks/chain.json"),
        r#"{"A": {"algorithm": "MatchTemplate", "template": "missing.png", "next": ["B"]},
            "B": {"algorithm": "JustReturn", "action": "Stop"}}"#,
    )
    .unwrap();
    let report = validate(dir.path(), ClientVariant::Cn, None);
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].code, "MissingTemplate");
    match ResourceSet::load(dir.path(), ClientVariant::Cn, None) {
        Err(e) => assert_eq!(e.code, MaaCode::ResourceError),
        Ok(_) => panic!("load must fail when an explicit template is missing"),
    }
}

#[test]
fn digest_mismatch_against_manifest_is_error() {
    let dir = tempfile::tempdir().unwrap();
    build_fixture(dir.path());
    std::fs::write(
        dir.path().join("PaddleOCR/rec/version.txt"),
        "fixture_rec\nONNX SHA-256: deadbeef\nDictionary SHA-256: deadbeef\n",
    )
    .unwrap();
    let report = validate(dir.path(), ClientVariant::Cn, None);
    assert!(
        report
            .errors
            .iter()
            .any(|d| d.code == "ModelDigestMismatch"),
        "{:?}",
        report.errors
    );
}

#[test]
fn digest_matches_manifest_and_is_reported_checked() {
    let dir = tempfile::tempdir().unwrap();
    build_fixture(dir.path());
    // sha256("fixture-rec")
    let rec_hash = {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(b"fixture-rec");
        hex::encode(h.finalize())
    };
    let keys_hash = {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(b"a\nb\n");
        hex::encode(h.finalize())
    };
    std::fs::write(
        dir.path().join("PaddleOCR/rec/version.txt"),
        format!("fixture_rec\nONNX SHA-256: {rec_hash}\nDictionary SHA-256: {keys_hash}\n"),
    )
    .unwrap();
    let report = validate(dir.path(), ClientVariant::Cn, None);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(report.ocr.digests_checked);
}

#[test]
fn variant_overlay_merges_without_basetask_and_replaces_with_basetask() {
    let dir = tempfile::tempdir().unwrap();
    build_fixture(dir.path());
    std::fs::write(
        dir.path().join("tasks/chain.json"),
        r#"{
          "A": {"algorithm": "MatchTemplate", "template": "t.png", "next": ["B"]},
          "B": {"algorithm": "JustReturn", "action": "Stop"},
          "C": {"algorithm": "JustReturn", "next": ["B"]}
        }"#,
    )
    .unwrap();
    let patch_dir = dir.path().join("global/YoStarEN/resource/tasks");
    std::fs::create_dir_all(patch_dir.parent().unwrap().join("template")).unwrap();
    std::fs::create_dir_all(&patch_dir).unwrap();
    std::fs::write(
        patch_dir.join("patch.json"),
        r#"{
          "A": {"next": ["C"]},
          "C": {"baseTask": "B", "action": "Stop"}
        }"#,
    )
    .unwrap();
    let set = ResourceSet::load(dir.path(), ClientVariant::YoStarEn, None).unwrap();
    assert_eq!(set.nodes["A"].next, vec!["C".to_string()]);
    // fields not mentioned in the patch are kept
    assert_eq!(set.nodes["A"].algorithm.as_deref(), Some("MatchTemplate"));
    // baseTask → full replacement
    assert_eq!(set.nodes["C"].base_task.as_deref(), Some("B"));
    assert!(set.nodes["C"].next.is_empty());
}

#[test]
fn official_resource_snapshot_regression() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/MaaAssistantArknights/resource");
    if !root.is_dir() {
        eprintln!("skipping: vendor resource snapshot not present");
        return;
    }
    let lock_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../resource.lock");
    let lock = ResourceLock::from_path(&lock_path).unwrap();
    let report = validate(&root, ClientVariant::Cn, Some(&lock));
    assert!(
        report.errors.is_empty(),
        "errors: {:?}",
        &report.errors[..report.errors.len().min(5)]
    );
    assert_eq!(report.stats.task_files, 91);
    assert_eq!(report.stats.nodes, 4076);
    assert_eq!(report.stats.templates, 2918);
    assert!(report.ocr.digests_checked);
    assert_eq!(
        report.ocr.rec_version.as_deref(),
        Some("PP-OCRv6_small_rec_infer")
    );
    let set = ResourceSet::load(&root, ClientVariant::Cn, Some(&lock)).unwrap();
    assert_eq!(set.nodes.len(), 4076);
}
