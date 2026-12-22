//! Real-process CLI checks for exit codes and redacted error output.

use std::path::PathBuf;

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;

fn fixture(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)
}

#[test]
fn diagnose_sample_out_refuses_testdata_and_fixtures_without_confirmation() {
    let guard = fixture("tests/fixtures/fight_guard_failed.json");
    let temp = tempfile::tempdir().unwrap();
    for protected in ["testdata", "fixtures"] {
        let out = temp.path().join("nested").join(protected);
        cargo_bin_cmd!("maa-agent")
            .args([
                "diagnose",
                "--trace",
                guard.to_str().unwrap(),
                "--sample-out",
                out.to_str().unwrap(),
            ])
            .assert()
            .failure()
            .code(2)
            .stderr(
                predicate::str::contains(
                    "refusing to write into testdata/fixtures without --confirm-testdata",
                )
                .and(predicate::str::contains("\"error\":\"maa-agent\"")),
            );
        assert!(!out.exists(), "refusal must not create {}", out.display());
    }
}
