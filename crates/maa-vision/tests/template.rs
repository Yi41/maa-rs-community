//! Template matching vs. OpenCV (cv2 4.11) oracle fixture, tolerance 1e-3.

use std::path::PathBuf;

use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_vision::{match_template, TemplateData};

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/vision_match_fixture")
}

fn arr(v: &serde_json::Value) -> [i32; 4] {
    let a = v.as_array().expect("rect array");
    [
        a[0].as_i64().unwrap() as i32,
        a[1].as_i64().unwrap() as i32,
        a[2].as_i64().unwrap() as i32,
        a[3].as_i64().unwrap() as i32,
    ]
}

#[test]
fn template_match_matches_cv2_oracle() {
    let dir = fixture_dir();
    let expected: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("expected.json")).unwrap()).unwrap();
    let img = image::open(dir.join("frame.png")).unwrap().to_rgba8();
    let (w, h) = image::GenericImageView::dimensions(&img);
    let frame = Frame::new("fixture-frame", w, h, img.into_raw());
    let tpl = TemplateData::from_png(&dir.join("template.png")).unwrap();

    // Full-frame match
    let m = match_template(&frame, None, &tpl, 0.8).unwrap();
    assert!(m.matched, "expected match, score={}", m.score);
    assert_eq!(m.rect.unwrap().to_array(), arr(&expected["rect"]));
    let cv2 = expected["cv2_score"].as_f64().unwrap();
    assert!(
        (m.score - cv2).abs() <= 1e-3,
        "rust score {} vs cv2 {}",
        m.score,
        cv2
    );

    // ROI that excludes the template (left 150 px)
    let roi = Rect::new(0, 0, 150, 180);
    let m2 = match_template(&frame, Some(roi), &tpl, 0.8).unwrap();
    assert!(!m2.matched, "must not match outside the template area");
    let cv2_roi = expected["roi_left150_score"].as_f64().unwrap();
    assert!(
        (m2.score - cv2_roi).abs() <= 1e-3,
        "rust roi score {} vs cv2 {}",
        m2.score,
        cv2_roi
    );

    // ROI that contains the template with offset → rect must be translated back to frame coordinates
    let roi2 = Rect::new(180, 90, 100, 80);
    let m3 = match_template(&frame, Some(roi2), &tpl, 0.8).unwrap();
    assert!(m3.matched);
    assert_eq!(m3.rect.unwrap().to_array(), [203, 117, 36, 24]);

    // ROI smaller than template → unmatched with explicit note instead of an error
    let tiny = Rect::new(200, 110, 10, 10);
    let m4 = match_template(&frame, Some(tiny), &tpl, 0.8).unwrap();
    assert!(!m4.matched);
    assert!(m4.note.is_some());
}
