use super::*;
use std::ffi::OsString;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use serde_json::json;

fn make_png(w: u32, h: u32) -> Vec<u8> {
    let img = RgbaImage::from_pixel(w, h, Rgba([10, 20, 30, 255]));
    let mut buf = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(img)
        .write_to(&mut buf, ImageFormat::Png)
        .unwrap();
    buf.into_inner()
}

#[test]
fn adb_config_defaults_require_1280x720_and_no_hardcoded_serial() {
    let cfg = AdbConfig::default();
    assert_eq!(cfg.serial, None);
    assert_eq!(cfg.expected_size, Some((1280, 720)));
    assert_eq!(cfg.touch_mode, TouchMode::Auto);
    let cfg = cfg.with_serial("127.0.0.1:16384");
    assert_eq!(cfg.serial.as_deref(), Some("127.0.0.1:16384"));
}

#[test]
fn adb_argv_places_serial_before_subcommand_without_host_shell() {
    let argv = build_adb_args(Some("127.0.0.1:16384"), &["exec-out", "screencap", "-p"]);
    let argv: Vec<String> = argv
        .into_iter()
        .map(|s| s.to_string_lossy().to_string())
        .collect();
    assert_eq!(
        argv,
        vec!["-s", "127.0.0.1:16384", "exec-out", "screencap", "-p"]
    );
    assert!(!argv.iter().any(|a| a == "/C" || a == "cmd.exe"));
    let plain = build_adb_args(None, &["get-state"]);
    assert_eq!(plain.len(), 1);
}

#[test]
fn decode_accepts_1280x720_png_raw_bytes() {
    let png = make_png(1280, 720);
    let (w, h, rgba) = decode_screenshot(&png, Some((1280, 720))).unwrap();
    assert_eq!((w, h), (1280, 720));
    assert_eq!(rgba.len(), 1280 * 720 * 4);
}

#[test]
fn decode_rejects_non_1280x720_with_explicit_error() {
    let png = make_png(64, 48);
    let err = decode_screenshot(&png, Some((1280, 720))).unwrap_err();
    assert_eq!(err.code, MaaCode::DeviceError);
    assert!(!err.retriable);
    assert!(err.message.contains("64x48"), "{}", err.message);
    assert!(err.message.contains("1280x720"), "{}", err.message);
    let ctx = &err.context;
    assert_eq!(ctx["actual"], json!([64, 48]));
}

#[test]
fn decode_accepts_other_size_when_check_disabled() {
    let png = make_png(64, 48);
    let (w, h, _) = decode_screenshot(&png, None).unwrap();
    assert_eq!((w, h), (64, 48));
}

#[test]
fn decode_rejects_crlf_corrupted_png_bytes() {
    let png = make_png(128, 128);
    let mut corrupted = Vec::with_capacity(png.len() * 2);
    for b in &png {
        if *b == b'\n' {
            corrupted.extend_from_slice(b"\r\n");
        } else {
            corrupted.push(*b);
        }
    }
    let err = decode_screenshot(&corrupted, Some((128, 128))).unwrap_err();
    assert_eq!(err.code, MaaCode::DeviceError);
    assert!(err.message.contains("PNG"), "{}", err.message);
}

#[test]
fn decode_rejects_text_or_truncated_bytes() {
    let err =
        decode_screenshot(b"not a png at all, text pipe output", Some((1280, 720))).unwrap_err();
    assert_eq!(err.code, MaaCode::DeviceError);
    let png = make_png(32, 32);
    let err = decode_screenshot(&png[..20], Some((32, 32))).unwrap_err();
    assert_eq!(err.code, MaaCode::DeviceError);
}

#[test]
fn minitouch_abi_mapping_matches_bundled_binaries() {
    assert_eq!(
        minitouch_binary_for_abi("arm64-v8a\n"),
        Some("arm64-v8a/minitouch")
    );
    assert_eq!(minitouch_binary_for_abi("x86_64"), Some("x86_64/minitouch"));
    assert_eq!(
        minitouch_binary_for_abi("armeabi-v7a"),
        Some("armeabi-v7a/minitouch")
    );
    assert_eq!(minitouch_binary_for_abi("mips64"), None);
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("vendor/MaaAssistantArknights/resource/minitouch");
    if root.is_dir() {
        for abi in ["arm64-v8a", "armeabi-v7a", "armeabi", "x86", "x86_64"] {
            let rel = minitouch_binary_for_abi(abi).unwrap();
            assert!(
                root.join(rel).is_file(),
                "missing {}",
                root.join(rel).display()
            );
        }
        assert!(root.join("maatouch/minitouch").is_file());
    }
}

#[test]
fn minitouch_banner_parses_landscape_dimensions() {
    let portrait_lines = vec![
        "v 1".to_string(),
        "^ 10 720 1280 2048".to_string(),
        "$ 4096".to_string(),
    ];
    let portrait = parse_minitouch_banner(&portrait_lines).unwrap();
    assert_eq!(
        portrait,
        MinitouchBanner {
            max_x: 720,
            max_y: 1280,
            max_pressure: 2048
        }
    );
    let landscape_lines = vec![
        "v 1".to_string(),
        "^ 10 1280 720 2048".to_string(),
        "$ 4096".to_string(),
    ];
    let landscape = parse_minitouch_banner(&landscape_lines).unwrap();
    assert_eq!(
        landscape,
        MinitouchBanner {
            max_x: 1280,
            max_y: 720,
            max_pressure: 2048
        }
    );
}

#[test]
fn minitouch_banner_requires_control_and_pressure_lines() {
    let missing_dollar = vec!["v 1".to_string(), "^ 10 720 1280 2048".to_string()];
    assert!(parse_minitouch_banner(&missing_dollar)
        .unwrap_err()
        .contains("$"));
    let missing_control = vec!["v 1".to_string(), "$ 4096".to_string()];
    assert!(parse_minitouch_banner(&missing_control)
        .unwrap_err()
        .contains("^"));
    let malformed = vec!["^ 10 abc 1280 2048".to_string(), "$ 4096".to_string()];
    assert!(parse_minitouch_banner(&malformed).is_err());
}

#[test]
fn minitouch_coordinate_scaling_is_landscape_and_clamped() {
    assert_eq!(
        scale_to_minitouch(640, 360, 1280, 720, 1280, 720),
        (640, 360)
    );
    assert_eq!(
        scale_to_minitouch(1279, 719, 1280, 720, 2000, 1000),
        (1998, 999)
    );
    assert_eq!(
        scale_to_minitouch(5000, 5000, 1280, 720, 1280, 720),
        (1280, 720)
    );
}

#[test]
fn capture_metrics_track_success_and_failure() {
    let mut m = CaptureMetrics::default();
    m.record(100, true);
    m.record(50, false);
    m.record(300, true);
    assert_eq!(m.captures, 2);
    assert_eq!(m.failures, 1);
    assert_eq!(m.last_ms, Some(300));
    assert_eq!(m.min_ms, Some(100));
    assert_eq!(m.max_ms, Some(300));
    assert_eq!(m.avg_ms(), Some(200.0));
}

#[test]
fn controller_starts_disconnected_and_reports_uninitialized_touch() {
    let ctl = AdbController::new(AdbConfig::new("adb"));
    assert!(!ctl.is_connected());
    assert_eq!(ctl.touch_backend(), TouchBackend::Uninitialized);
    assert_eq!(ctl.last_capture_ms(), None);
    let err = ctl.capture().unwrap_err();
    assert_eq!(err.code, MaaCode::DeviceError);
    assert!(err.retriable);
}
#[test]
fn adb_config_timeouts_fit_mid_run_disconnect_budget() {
    let cfg = AdbConfig::default();
    assert!(cfg.capture_timeout_ms <= 4_000);
    assert!(cfg.touch_timeout_ms <= 4_000);
    assert_eq!(cfg.command_timeout_ms, 10_000);
}

#[cfg(unix)]
#[test]
fn cancel_inflight_kills_blocked_child_and_reset_allows_new_command() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!(
        "maa-adb-cancel-{}-{}",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let slow = dir.join("slow.sh");
    std::fs::write(&slow, "#!/bin/sh\nexec sleep 10\n").unwrap();
    std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o755)).unwrap();
    let fast = dir.join("fast.sh");
    std::fs::write(&fast, "#!/bin/sh\nprintf hi\n").unwrap();
    std::fs::set_permissions(&fast, std::fs::Permissions::from_mode(0o755)).unwrap();

    let token = Arc::new(CancelToken::default());
    let token_thread = token.clone();
    let slow_path = slow.clone();
    let handle =
        thread::spawn(move || run_process_cancelable(&slow_path, &[], 5_000, Some(&token_thread)));
    thread::sleep(Duration::from_millis(120));
    let started = Instant::now();
    token.cancel();
    let result = handle.join().unwrap();
    assert!(
        matches!(result, Err(ProcError::CancelledAfterSpawn)),
        "{result:?}"
    );
    assert!(started.elapsed() < Duration::from_millis(800));

    let blocked = run_process_cancelable(&fast, &[], 1_000, Some(&token));
    assert!(matches!(blocked, Err(ProcError::CancelledBeforeSpawn)));
    token.reset();
    let ok = run_process_cancelable(&fast, &[], 1_000, Some(&token)).unwrap();
    assert!(ok.success);
    assert_eq!(String::from_utf8_lossy(&ok.stdout), "hi");
    let _ = std::fs::remove_dir_all(&dir);
}
struct FailingWriter;
impl Write for FailingWriter {
    fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "injected write failure",
        ))
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "injected flush failure",
        ))
    }
}

fn spawn_sleeper_child() -> Child {
    #[cfg(windows)]
    {
        Command::new("cmd")
            .args(["/C", "ping", "-n", "6", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }
    #[cfg(not(windows))]
    {
        Command::new("sh")
            .args(["-c", "sleep 5"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }
}

#[test]
fn adb_input_errors_are_mapped_by_phase_not_dropped() {
    use crate::surface::InputDispatchStatus;

    let timeout = adb_input_proc_error_result("adb_input_tap", ProcError::Timeout(1200));
    assert_eq!(timeout.status, InputDispatchStatus::Unknown);
    assert!(timeout.detail.unwrap().contains("timeout_after_spawn"));
    let cancelled_before =
        adb_input_proc_error_result("adb_input_tap", ProcError::CancelledBeforeSpawn);
    assert_eq!(cancelled_before.status, InputDispatchStatus::Dropped);
    assert!(cancelled_before
        .detail
        .as_deref()
        .unwrap()
        .contains("cancelled_before_spawn"));
    let cancelled_after =
        adb_input_proc_error_result("adb_input_tap", ProcError::CancelledAfterSpawn);
    assert_eq!(cancelled_after.status, InputDispatchStatus::Unknown);
    assert!(cancelled_after
        .detail
        .as_deref()
        .unwrap()
        .contains("cancelled_after_spawn"));
    let wait_failed = adb_input_proc_error_result(
        "adb_input_tap",
        ProcError::Wait("injected wait failure".into()),
    );
    assert_eq!(wait_failed.status, InputDispatchStatus::Unknown);
    let spawn_failed =
        adb_input_proc_error_result("adb_input_tap", ProcError::Spawn("no such binary".into()));
    assert_eq!(spawn_failed.status, InputDispatchStatus::Dropped);

    let ok = RawOutput {
        success: true,
        code: Some(0),
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    assert_eq!(
        adb_input_output_result("adb_input_tap", &ok).status,
        InputDispatchStatus::Accepted
    );
    let permission = RawOutput {
        success: false,
        code: Some(1),
        stdout: Vec::new(),
        stderr: b"java.lang.SecurityException: Permission Denied".to_vec(),
    };
    assert_eq!(
        adb_input_output_result("adb_input_tap", &permission).status,
        InputDispatchStatus::PermissionDenied
    );
    let interrupted = RawOutput {
        success: false,
        code: Some(1),
        stdout: Vec::new(),
        stderr: b"error: closed broken pipe".to_vec(),
    };
    assert_eq!(
        adb_input_output_result("adb_input_tap", &interrupted).status,
        InputDispatchStatus::Unknown
    );
    let prewrite = RawOutput {
        success: false,
        code: Some(1),
        stdout: Vec::new(),
        stderr: b"error: device '127.0.0.1:16384' not found".to_vec(),
    };
    assert_eq!(
        adb_input_output_result("adb_input_tap", &prewrite).status,
        InputDispatchStatus::Dropped
    );
}

#[test]
fn minitouch_after_write_failure_returns_unknown_without_adb_fallback() {
    use crate::surface::InputDispatchStatus;

    let ctl = AdbController::new(AdbConfig::new("__definitely_missing_adb_binary_for_test__"));
    ctl.connected.store(true, Ordering::SeqCst);
    {
        let mut st = ctl.touch.lock().unwrap();
        st.initialized = true;
        st.backend = TouchBackend::Minitouch {
            abi: "x86_64".into(),
        };
        st.session = Some(MinitouchSession {
            child: spawn_sleeper_child(),
            stdin: Box::new(FailingWriter),
            max_x: 1280,
            max_y: 720,
            max_pressure: 2048,
            label: "minitouch",
        });
    }
    let r = ctl.dispatch_tap(100.0, 200.0);
    assert_eq!(
        r.status,
        InputDispatchStatus::Unknown,
        "after-write failure must be Unknown: {r:?}"
    );
    assert!(r
        .detail
        .as_deref()
        .unwrap()
        .contains("minitouch_write_failed_no_fallback"));
    // No adb fallback attempt was made for this gesture (it would have been Dropped because
    // the adb binary is missing).
    assert_eq!(ctl.touch_backend(), TouchBackend::AdbInput);
    assert!(ctl
        .touch_fallback_reason()
        .unwrap()
        .starts_with("minitouch_write_failed:"));
}

#[test]
fn minitouch_before_write_failure_allows_adb_fallback() {
    use crate::surface::InputDispatchStatus;

    let ctl = AdbController::new(AdbConfig::new("__definitely_missing_adb_binary_for_test__"));
    ctl.connected.store(true, Ordering::SeqCst);
    {
        let mut child = spawn_sleeper_child();
        let _ = child.kill();
        let _ = child.wait();
        let mut st = ctl.touch.lock().unwrap();
        st.initialized = true;
        st.backend = TouchBackend::Minitouch {
            abi: "x86_64".into(),
        };
        st.session = Some(MinitouchSession {
            child,
            stdin: Box::new(std::io::sink()),
            max_x: 1280,
            max_y: 720,
            max_pressure: 2048,
            label: "minitouch",
        });
    }
    let r = ctl.dispatch_tap(100.0, 200.0);
    assert_eq!(
        r.status,
        InputDispatchStatus::Dropped,
        "pre-write failure falls back to adb input (which then fails to spawn): {r:?}"
    );
    assert!(r
        .detail
        .as_deref()
        .unwrap()
        .contains("spawn_failed_before_write"));
    assert_eq!(ctl.touch_backend(), TouchBackend::AdbInput);
    assert!(ctl
        .touch_fallback_reason()
        .unwrap()
        .starts_with("minitouch_prewrite_failed:"));
}

#[test]
fn adb_dispatch_rejects_infinite_coordinates_as_dropped() {
    use crate::surface::InputDispatchStatus;

    let ctl = AdbController::new(AdbConfig::new("__definitely_missing_adb_binary_for_test__"));
    ctl.connected.store(true, Ordering::SeqCst);
    {
        let mut st = ctl.touch.lock().unwrap();
        st.initialized = true;
        st.backend = TouchBackend::AdbInput;
    }
    let r = ctl.dispatch_tap(f64::INFINITY, 10.0);
    assert_eq!(r.status, InputDispatchStatus::Dropped);
    assert_eq!(r.detail.as_deref(), Some("point_not_finite"));
    let r2 = ctl.dispatch_swipe((0.0, 0.0), (5000.0, 10.0), 10);
    assert_eq!(r2.status, InputDispatchStatus::Dropped);
    assert_eq!(r2.detail.as_deref(), Some("point_out_of_bounds"));
}

#[test]
fn cancelled_controller_rejects_input_before_write() {
    use crate::surface::InputDispatchStatus;

    let ctl = AdbController::new(AdbConfig::new("__definitely_missing_adb_binary_for_test__"));
    ctl.connected.store(true, Ordering::SeqCst);
    {
        let mut st = ctl.touch.lock().unwrap();
        st.initialized = true;
        st.backend = TouchBackend::AdbInput;
    }
    ctl.cancel_inflight();
    let tap = ctl.dispatch_tap(100.0, 200.0);
    assert_eq!(tap.status, InputDispatchStatus::Dropped);
    assert_eq!(tap.detail.as_deref(), Some("cancelled_before_write"));
    let swipe = ctl.dispatch_swipe((10.0, 10.0), (50.0, 50.0), 50);
    assert_eq!(swipe.status, InputDispatchStatus::Dropped);
    assert_eq!(swipe.detail.as_deref(), Some("cancelled_before_write"));
    ctl.clear_cancel();
    // After reset, dispatch reaches adb again and fails at spawn (missing binary), proving
    // the cancel guard was the only refusal while set.
    let after = ctl.dispatch_tap(100.0, 200.0);
    assert_eq!(after.status, InputDispatchStatus::Dropped);
    assert!(after
        .detail
        .as_deref()
        .unwrap()
        .contains("spawn_failed_before_write"));
}

#[test]
fn f_p1_27_minitouch_start_aborts_promptly_on_cancel_token() {
    let cancel = Arc::new(CancelToken::default());
    let cancel_bg = Arc::clone(&cancel);
    let trigger = thread::spawn(move || {
        thread::sleep(Duration::from_millis(60));
        cancel_bg.cancel();
    });

    #[cfg(windows)]
    let (prog, args): (&Path, Vec<OsString>) = (
        Path::new("cmd"),
        vec![
            OsString::from("/C"),
            OsString::from("ping -n 6 127.0.0.1 >nul"),
        ],
    );
    #[cfg(not(windows))]
    let (prog, args): (&Path, Vec<OsString>) = (
        Path::new("sh"),
        vec![OsString::from("-c"), OsString::from("sleep 5")],
    );

    let started = Instant::now();
    let res = MinitouchSession::start(prog, &args, "minitouch", 5_000, &cancel);
    trigger.join().unwrap();
    assert!(
        matches!(res, Err(TouchInitError::Cancelled(_))),
        "expected Cancelled error"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "MinitouchSession::start did not abort promptly on cancel: {:?}",
        started.elapsed()
    );
}

#[test]
fn f_p1_27_ensure_touch_does_not_hold_touch_lock_or_latch_fallback_on_cancel() {
    // 1. Pre-cancelled token must abort without latching initialized=true / AdbInput fallback.
    let ctl = AdbController::new(AdbConfig::new("__missing_adb__"));
    ctl.cancel.cancel();
    let err = ctl.ensure_touch().unwrap_err();
    assert_eq!(err.code, MaaCode::DeviceError);
    assert!(
        !ctl.touch.lock().unwrap().initialized,
        "cancelled ensure_touch must not permanently latch initialized=true"
    );

    // 2. While ensure_touch runs a slow subprocess, self.touch lock must remain free.
    #[cfg(not(windows))]
    {
        let dir = std::env::temp_dir().join(format!("maa_adb_slow_stub_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let script = dir.join("fake_adb.sh");
        std::fs::write(&script, "#!/bin/sh\nsleep 2\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let mut cfg = AdbConfig::new(&script);
        cfg.touch_timeout_ms = 5_000;
        let slow_ctl = Arc::new(AdbController::new(cfg));
        let ctl_bg = Arc::clone(&slow_ctl);
        let worker = thread::spawn(move || ctl_bg.ensure_touch());

        // Give worker time to enter getprop subprocess.
        thread::sleep(Duration::from_millis(80));
        // self.touch must NOT be locked while subprocess I/O is in flight!
        assert!(
            slow_ctl.touch.try_lock().is_ok(),
            "ensure_touch held self.touch mutex during subprocess I/O"
        );
        // Cancelling must abort promptly and leave initialized == false.
        slow_ctl.cancel.cancel();
        let res = worker.join().unwrap();
        assert!(res.is_err());
        assert!(
            !slow_ctl.touch.lock().unwrap().initialized,
            "cancelled ensure_touch must not permanently fall back to AdbInput"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn f_p2_022_minitouch_scales_non_baseline_surfaces_and_rotates_portrait_sensors() {
    // Non-1280x720 landscape surface (1920x1080) onto a landscape sensor (1280x720)
    assert_eq!(
        scale_to_minitouch(960, 540, 1920, 1080, 1280, 720),
        (640, 360)
    );
    // Landscape surface (1280x720) onto a portrait touch sensor (720x1280)
    assert_eq!(scale_to_minitouch(0, 0, 1280, 720, 720, 1280), (720, 0));
    assert_eq!(
        scale_to_minitouch(640, 360, 1280, 720, 720, 1280),
        (360, 640)
    );
    assert_eq!(
        scale_to_minitouch(1280, 720, 1280, 720, 720, 1280),
        (0, 1280)
    );

    // screen_bounds() tracks live last_frame_size when expected_size is None.
    let ctl = AdbController::new(AdbConfig::new("adb").with_expected_size(None));
    assert_eq!(ctl.screen_bounds(), (1280, 720));
    *ctl.last_frame_size.lock().unwrap() = Some((1920, 1080));
    assert_eq!(ctl.screen_bounds(), (1920, 1080));
    assert_eq!(ctl.clamp_point(1600.0, 900.0).unwrap(), (1600, 900));
}

#[test]
fn f_p2_023_minitouch_swipe_blocks_for_gesture_duration_and_respects_cancel() {
    let cancel = CancelToken::default();
    let mut session = MinitouchSession {
        child: spawn_sleeper_child(),
        stdin: Box::new(std::io::sink()),
        max_x: 1280,
        max_y: 720,
        max_pressure: 2048,
        label: "minitouch",
    };
    let started = Instant::now();
    session
        .swipe((100, 100), (500, 100), 140, (1280, 720), &cancel)
        .unwrap();
    // 6 steps * (140 / 7 = 20ms) = 120ms synchronous wait.
    assert!(
        started.elapsed() >= Duration::from_millis(100),
        "minitouch swipe returned too early: {:?}",
        started.elapsed()
    );

    // Cancelling mid-wait aborts promptly with AfterWrite (mapped to Unknown).
    let cancel_arc = Arc::new(CancelToken::default());
    let cancel_bg = Arc::clone(&cancel_arc);
    let trigger = thread::spawn(move || {
        thread::sleep(Duration::from_millis(30));
        cancel_bg.cancel();
    });
    let cancel_started = Instant::now();
    let err = session
        .swipe((100, 100), (500, 100), 700, (1280, 720), &cancel_arc)
        .unwrap_err();
    trigger.join().unwrap();
    assert!(matches!(err, MinitouchWriteError::AfterWrite(_)));
    assert!(cancel_started.elapsed() < Duration::from_millis(300));
}

#[test]
fn f_p2_024_adb_input_cancelled_before_spawn_maps_to_dropped() {
    use crate::surface::InputDispatchStatus;

    let ctl = AdbController::new(AdbConfig::new("__missing_adb__"));
    ctl.cancel.cancel();
    let tap = ctl.adb_input_tap_result(100, 200);
    assert_eq!(tap.status, InputDispatchStatus::Dropped);
    assert_eq!(
        tap.detail.as_deref(),
        Some("adb_input_tap_cancelled_before_spawn")
    );
    let swipe = ctl.adb_input_swipe_result((10, 10), (50, 50), 100);
    assert_eq!(swipe.status, InputDispatchStatus::Dropped);
    assert_eq!(
        swipe.detail.as_deref(),
        Some("adb_input_swipe_cancelled_before_spawn")
    );
}

#[test]
fn f_p2_025_connect_resets_stale_touch_state_and_fallback() {
    let ctl = AdbController::new(AdbConfig::new("__missing_adb__"));
    {
        let mut st = ctl.touch.lock().unwrap();
        st.initialized = true;
        st.backend = TouchBackend::AdbInput;
        st.fallback_reason = Some("stale_failure".to_string());
        st.abi = Some("arm64-v8a".to_string());
        st.session = Some(MinitouchSession {
            child: spawn_sleeper_child(),
            stdin: Box::new(std::io::sink()),
            max_x: 1280,
            max_y: 720,
            max_pressure: 2048,
            label: "minitouch",
        });
    }
    // Even if reconnect fails (missing binary) or succeeds, stale TouchState is cleared.
    let _ = ctl.connect();
    assert_eq!(ctl.touch_backend(), TouchBackend::Uninitialized);
    assert_eq!(ctl.touch_fallback_reason(), None);
    assert_eq!(ctl.touch_abi(), None);
    let st = ctl.touch.lock().unwrap();
    assert!(!st.initialized);
    assert!(st.session.is_none());
}
