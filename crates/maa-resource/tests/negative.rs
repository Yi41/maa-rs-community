//! ≥10 negative fixtures: every case must be hit accurately and carry a JSON path.

use std::path::Path;

use maa_resource::{validate, ClientVariant, ResourceLock};
use maa_types::status::ValidationReport;

fn write_png(path: &Path, w: u32, h: u32, rgb: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    image::RgbImage::from_raw(w, h, rgb.to_vec())
        .unwrap()
        .save(path)
        .unwrap();
}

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

fn assert_hit(report: &ValidationReport, code: &str, json_path: &str) -> String {
    let d = report
        .errors
        .iter()
        .find(|d| d.code == code && d.json_path.as_deref() == Some(json_path))
        .unwrap_or_else(|| {
            panic!(
                "expected error {code} at {json_path}, got: {:?}",
                report
                    .errors
                    .iter()
                    .map(|d| (&d.code, &d.json_path, &d.message))
                    .collect::<Vec<_>>()
            )
        });
    assert!(d.file.is_some() || d.node.is_some() || !d.message.is_empty());
    d.message.clone()
}

fn lock_for_fixture() -> ResourceLock {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../resource.lock");
    ResourceLock::from_path(&path).expect("workspace resource.lock")
}

#[test]
fn negative_cases_are_hit_with_json_paths() {
    // 1. resource root missing
    {
        let dir = tempfile::tempdir().unwrap();
        let r = validate(&dir.path().join("nope"), ClientVariant::Cn, None);
        assert_hit(&r, "ResourceRootMissing", "$");
    }
    // 2. syntax error in task JSON
    {
        let dir = tempfile::tempdir().unwrap();
        build_fixture(dir.path());
        std::fs::write(dir.path().join("tasks/bad.json"), "{ not json").unwrap();
        let r = validate(dir.path(), ClientVariant::Cn, None);
        let msg = assert_hit(&r, "ParseError", "$");
        assert!(msg.contains("invalid JSON"), "{msg}");
        assert!(r.errors.iter().any(|d| d
            .file
            .as_deref()
            .map(|f| f.ends_with("bad.json"))
            .unwrap_or(false)));
    }
    // 3. task file root is not an object
    {
        let dir = tempfile::tempdir().unwrap();
        build_fixture(dir.path());
        std::fs::write(dir.path().join("tasks/arr.json"), "[1,2,3]").unwrap();
        let r = validate(dir.path(), ClientVariant::Cn, None);
        assert_hit(&r, "ParseError", "$");
    }
    // 4. node value is not an object
    {
        let dir = tempfile::tempdir().unwrap();
        build_fixture(dir.path());
        std::fs::write(
            dir.path().join("tasks/chain.json"),
            r#"{"A": [], "B": {"action": "Stop"}}"#,
        )
        .unwrap();
        let r = validate(dir.path(), ClientVariant::Cn, None);
        assert_hit(&r, "TaskNodeError", "$.nodes[\"A\"]");
    }
    // 5. wrong field type (`next` must be an array)
    {
        let dir = tempfile::tempdir().unwrap();
        build_fixture(dir.path());
        std::fs::write(
            dir.path().join("tasks/chain.json"),
            r#"{"A": {"algorithm": "MatchTemplate", "template": "t.png", "next": "B"}, "B": {"action": "Stop"}}"#,
        )
        .unwrap();
        let r = validate(dir.path(), ClientVariant::Cn, None);
        let msg = assert_hit(&r, "TaskNodeError", "$.nodes[\"A\"].next");
        assert!(
            msg.contains("`next`"),
            "message should name the offending field: {msg}"
        );
    }
    // 6. wrong scalar type (`maxTimes` must be an unsigned integer)
    {
        let dir = tempfile::tempdir().unwrap();
        build_fixture(dir.path());
        std::fs::write(
            dir.path().join("tasks/chain.json"),
            r#"{"A": {"algorithm": "MatchTemplate", "template": "t.png", "maxTimes": "three"}, "B": {"action": "Stop"}}"#,
        )
        .unwrap();
        let r = validate(dir.path(), ClientVariant::Cn, None);
        let msg = assert_hit(&r, "TaskNodeError", "$.nodes[\"A\"].maxTimes");
        assert!(msg.contains("`maxTimes`"), "{msg}");
    }
    // 7. explicit template missing
    {
        let dir = tempfile::tempdir().unwrap();
        build_fixture(dir.path());
        std::fs::write(
            dir.path().join("tasks/chain.json"),
            r#"{"A": {"algorithm": "MatchTemplate", "template": ["t.png", "missing.png"]}, "B": {"action": "Stop"}}"#,
        )
        .unwrap();
        let r = validate(dir.path(), ClientVariant::Cn, None);
        let msg = assert_hit(&r, "MissingTemplate", "$.nodes[\"A\"].template");
        assert!(msg.contains("missing.png"), "{msg}");
    }
    // 8. OCR model file missing
    {
        let dir = tempfile::tempdir().unwrap();
        build_fixture(dir.path());
        std::fs::remove_file(dir.path().join("PaddleOCR/det/inference.onnx")).unwrap();
        let r = validate(dir.path(), ClientVariant::Cn, None);
        assert_hit(
            &r,
            "MissingResourceFile",
            "$.ocr.files[\"PaddleOCR/det/inference.onnx\"]",
        );
    }
    // 9. ocr_config.json missing
    {
        let dir = tempfile::tempdir().unwrap();
        build_fixture(dir.path());
        std::fs::remove_file(dir.path().join("ocr_config.json")).unwrap();
        let r = validate(dir.path(), ClientVariant::Cn, None);
        assert_hit(
            &r,
            "MissingResourceFile",
            "$.ocr.files[\"ocr_config.json\"]",
        );
    }
    // 10. rec manifest digest mismatch (self-check against version.txt)
    {
        let dir = tempfile::tempdir().unwrap();
        build_fixture(dir.path());
        std::fs::write(
            dir.path().join("PaddleOCR/rec/version.txt"),
            "fixture_rec\nONNX SHA-256: deadbeef\nDictionary SHA-256: deadbeef\n",
        )
        .unwrap();
        let r = validate(dir.path(), ClientVariant::Cn, None);
        assert_hit(&r, "ModelDigestMismatch", "$.ocr.rec.inference_onnx_sha256");
        assert_hit(&r, "ModelDigestMismatch", "$.ocr.keys.sha256");
    }
    // 11. lock: det version mismatch + missing det digest provided
    {
        let dir = tempfile::tempdir().unwrap();
        build_fixture(dir.path());
        let mut lock = lock_for_fixture();
        lock.ocr.det_onnx_sha256 = None; // fixture has no manifest check for det
        let r = validate(dir.path(), ClientVariant::Cn, Some(&lock));
        assert_hit(&r, "ModelDigestMismatch", "$.ocr.det.version");
        assert_hit(&r, "ModelDigestMismatch", "$.ocr.rec.version");
        assert_hit(&r, "ModelDigestMismatch", "$.ocr.rec.inference_onnx_sha256");
        assert_hit(&r, "ModelDigestMismatch", "$.ocr.keys.sha256");
    }
    // 12. lock: det digest mismatch when lock pins one
    {
        let dir = tempfile::tempdir().unwrap();
        build_fixture(dir.path());
        let mut lock = lock_for_fixture();
        lock.ocr.det_onnx_sha256 = Some("00".repeat(32));
        let r = validate(dir.path(), ClientVariant::Cn, Some(&lock));
        assert_hit(&r, "ModelDigestMismatch", "$.ocr.det.inference_onnx_sha256");
    }
    // 13. unresolved next / exceededNext / baseTask are warnings with indexed json paths
    {
        let dir = tempfile::tempdir().unwrap();
        build_fixture(dir.path());
        std::fs::write(
            dir.path().join("tasks/chain.json"),
            r#"{
              "A": {"algorithm": "MatchTemplate", "template": "t.png", "next": ["B", "Ghost"], "exceededNext": ["Ghost2"], "baseTask": "GhostBase"},
              "B": {"algorithm": "JustReturn", "action": "Stop"}
            }"#,
        )
        .unwrap();
        let r = validate(dir.path(), ClientVariant::Cn, None);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        let warn = |path: &str| {
            r.warnings
                .iter()
                .find(|d| d.code == "UnresolvedRef" && d.json_path.as_deref() == Some(path))
                .unwrap_or_else(|| panic!("missing warning at {path}: {:?}", r.warnings))
        };
        warn("$.nodes[\"A\"].next[1]");
        warn("$.nodes[\"A\"].exceededNext[0]");
        assert!(r.warnings.iter().any(|d| d.code == "UnresolvedBaseTask"
            && d.json_path.as_deref() == Some("$.nodes[\"A\"].baseTask")));
    }
    // 14. `@` suffix fallback resolves via the right-hand part
    {
        let dir = tempfile::tempdir().unwrap();
        build_fixture(dir.path());
        std::fs::write(
            dir.path().join("tasks/chain.json"),
            r#"{
              "A": {"algorithm": "MatchTemplate", "template": "t.png", "next": ["SomeVariant@B"]},
              "B": {"algorithm": "JustReturn", "action": "Stop"}
            }"#,
        )
        .unwrap();
        let r = validate(dir.path(), ClientVariant::Cn, None);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert!(
            r.warnings.iter().all(|d| d.code != "UnresolvedRef"),
            "{:?}",
            r.warnings
        );
    }
}
