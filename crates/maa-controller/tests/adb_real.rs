//! Env-gated real-device ADB check (M1-A1 / A6 baseline).
//!
//! Skipped unless `MAA_TEST_ADB_SERIAL` is set. Example (Win11):
//! `$env:MAA_TEST_ADB_SERIAL="127.0.0.1:16384"`
//! `$env:MAA_ADB_PATH="C:\Android\platform-tools\adb.exe"`
//! `$env:MAA_MINITOUCH_ROOT="D:\maa-rs\vendor\MaaAssistantArknights\resource\minitouch"`
//! `cargo test -p maa-controller --test adb_real -- --nocapture`
//! Set `MAA_TEST_ADB_TOUCH=1` to also perform a center tap and print touch backend/fallback reason.

use maa_controller::{AdbConfig, AdbController, Controller, TouchMode};

#[test]
fn adb_real_device_capture_baseline_and_touch_probe() {
    let Ok(serial) = std::env::var("MAA_TEST_ADB_SERIAL") else {
        eprintln!("skip adb_real: MAA_TEST_ADB_SERIAL not set");
        return;
    };
    if serial.trim().is_empty() {
        eprintln!("skip adb_real: MAA_TEST_ADB_SERIAL is empty");
        return;
    }
    let adb = std::env::var("MAA_ADB_PATH").unwrap_or_else(|_| "adb".to_string());
    let mut cfg = AdbConfig::new(adb)
        .with_serial(serial.trim())
        .with_expected_size(Some((1280, 720)));
    if let Ok(mode) = std::env::var("MAA_TEST_ADB_TOUCH_MODE") {
        cfg = cfg.with_touch_mode(match mode.to_ascii_lowercase().as_str() {
            "minitouch" => TouchMode::Minitouch,
            "maatouch" => TouchMode::Maatouch,
            "adb" | "adbinput" | "adb_input" => TouchMode::AdbInput,
            _ => TouchMode::Auto,
        });
    }
    if let Ok(root) = std::env::var("MAA_MINITOUCH_ROOT") {
        if !root.trim().is_empty() {
            cfg = cfg.with_minitouch_root(root.trim());
        }
    }
    let ctl = AdbController::new(cfg);
    ctl.connect().expect("adb connect (get-state == device)");
    assert!(ctl.is_connected());
    println!("connected serial={serial} adb={:?}", ctl.config().adb_path);

    let mut samples = Vec::new();
    for i in 0..5 {
        let frame = ctl.capture().expect("capture 1280x720 PNG");
        assert_eq!((frame.width, frame.height), (1280, 720));
        assert!(frame.is_valid());
        let ms = ctl.last_capture_ms().expect("latency recorded");
        samples.push(ms);
        println!(
            "capture[{i}] {ms} ms frame_id={} rgba_bytes={} captured_at={}",
            frame.id,
            frame.rgba.len(),
            frame.captured_at
        );
    }
    let metrics = ctl.capture_metrics();
    println!(
        "capture_metrics: captures={} failures={} last_ms={:?} min_ms={:?} max_ms={:?} avg_ms={:?} samples_ms={samples:?}",
        metrics.captures,
        metrics.failures,
        metrics.last_ms,
        metrics.min_ms,
        metrics.max_ms,
        metrics.avg_ms()
    );

    if std::env::var("MAA_TEST_ADB_TOUCH").ok().as_deref() == Some("1") {
        ctl.click(640.0, 360.0).expect("center click");
        println!(
            "touch_probe: backend={:?} abi={:?} fallback_reason={:?}",
            ctl.touch_backend(),
            ctl.touch_abi(),
            ctl.touch_fallback_reason()
        );
    }
    ctl.disconnect();
    assert!(!ctl.is_connected());
}
