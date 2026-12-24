use std::sync::{Arc, Mutex};

use maa_controller::{
    is_frame_all_black, map_surface_point_to_pc, InputDispatchResult, InputDispatchStatus,
    MappedPcPoint, PcClientRect, PcInputMode, PcWindowBackend, PcWindowMetrics,
    PcWindowRuntimeProvider, RuntimeProvider, SurfaceAvailability, SurfaceTarget, WindowFocus,
    WindowState, WindowVisibility,
};
use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;

struct FakePcBackend {
    metrics: Mutex<PcWindowMetrics>,
    next_frame: Mutex<Frame>,
    taps: Mutex<Vec<MappedPcPoint>>,
    swipes: Mutex<Vec<(MappedPcPoint, MappedPcPoint, u64)>>,
    keys: Mutex<Vec<String>>,
}

impl FakePcBackend {
    fn new(metrics: PcWindowMetrics, frame: Frame) -> Self {
        Self {
            metrics: Mutex::new(metrics),
            next_frame: Mutex::new(frame),
            taps: Mutex::new(Vec::new()),
            swipes: Mutex::new(Vec::new()),
            keys: Mutex::new(Vec::new()),
        }
    }

    fn set_metrics(&self, m: PcWindowMetrics) {
        *self.metrics.lock().unwrap() = m;
    }

    fn set_frame(&self, f: Frame) {
        *self.next_frame.lock().unwrap() = f;
    }

    fn tap_count(&self) -> usize {
        self.taps.lock().unwrap().len()
    }
}

impl PcWindowBackend for FakePcBackend {
    fn discover_windows(&self) -> Result<Vec<SurfaceTarget>, MaaError> {
        let m = self.metrics.lock().unwrap().clone();
        Ok(vec![SurfaceTarget {
            surface_id: format!("pc_window:{}", m.window_id),
            provider: "pc_window".to_string(),
            address: Some(m.window_id),
            label: Some(m.title),
        }])
    }

    fn query_metrics(&self, window_id: &str) -> Result<PcWindowMetrics, MaaError> {
        let m = self.metrics.lock().unwrap().clone();
        if m.window_id != window_id {
            return Err(MaaError::new(MaaCode::NotConnected, "window not found"));
        }
        Ok(m)
    }

    fn capture_client_rgba(&self, window_id: &str) -> Result<Frame, MaaError> {
        let _ = self.query_metrics(window_id)?;
        Ok(self.next_frame.lock().unwrap().clone())
    }

    fn send_tap(&self, _window_id: &str, point: MappedPcPoint) -> InputDispatchResult {
        self.taps.lock().unwrap().push(point);
        InputDispatchResult::accepted()
    }

    fn send_swipe(
        &self,
        _window_id: &str,
        from: MappedPcPoint,
        to: MappedPcPoint,
        duration_ms: u64,
    ) -> InputDispatchResult {
        self.swipes.lock().unwrap().push((from, to, duration_ms));
        InputDispatchResult::accepted()
    }

    fn send_key(&self, _window_id: &str, key: &str) -> InputDispatchResult {
        self.keys.lock().unwrap().push(key.to_string());
        InputDispatchResult::accepted()
    }
}

fn solid_frame(id: &str, w: u32, h: u32, rgba: [u8; 4]) -> Frame {
    let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
    for px in buf.as_chunks_mut::<4>().0 {
        *px = rgba;
    }
    Frame::new(id, w, h, buf)
}

#[test]
fn multi_monitor_negative_origin_and_dpi_mapping_rejects_out_of_bounds() {
    // Secondary monitor on the left of primary: client area at (-1920, 40), size 1920x1080, 150% DPI (144)
    let client = PcClientRect::new(-1920, 40, 1920, 1080, 144);
    assert!((client.dpi_scale() - 1.5).abs() < 1e-6);

    // Center of a 1920x1080 frame -> client (960, 540) -> desktop (-960, 580)
    let mapped = map_surface_point_to_pc(960.0, 540.0, 1920, 1080, client).expect("valid center");
    assert_eq!(mapped.client_x, 960);
    assert_eq!(mapped.client_y, 540);
    assert_eq!(mapped.desktop_x, -960);
    assert_eq!(mapped.desktop_y, 580);

    // Out-of-bounds coordinates MUST be rejected (never clamped onto taskbar or another window)
    assert!(map_surface_point_to_pc(-1.0, 100.0, 1920, 1080, client).is_err());
    assert!(map_surface_point_to_pc(1920.0, 100.0, 1920, 1080, client).is_err());
    assert!(map_surface_point_to_pc(100.0, 1080.0, 1920, 1080, client).is_err());
    assert!(map_surface_point_to_pc(f64::NAN, 100.0, 1920, 1080, client).is_err());
}

#[test]
fn minimized_hidden_and_unfocused_foreground_windows_drop_input_safely() {
    let base_metrics = PcWindowMetrics {
        window_id: "hwnd:0x1001".to_string(),
        title: "Arknights PC".to_string(),
        client_rect: PcClientRect::new(100, 38, 1920, 1080, 144),
        window_state: WindowState {
            visibility: WindowVisibility::Visible,
            focus: WindowFocus::Focused,
            minimized: Some(false),
        },
        input_mode: PcInputMode::ForegroundOnly,
        key_input_supported: true,
    };

    let backend = Arc::new(FakePcBackend::new(
        base_metrics.clone(),
        solid_frame("ui-1080p", 1920, 1080, [40, 60, 90, 255]),
    ));
    let provider = PcWindowRuntimeProvider::new("hwnd:0x1001", backend.clone());
    assert_eq!(provider.discover().expect("discover").len(), 1);

    let session = provider.open().expect("open session");
    assert_eq!(session.info().provider, "pc_window");
    assert_eq!(session.info().geometry.dpi, Some(144));
    assert!(!session.info().capabilities.supports_background_input);

    // 1. Visible + Focused -> click accepted & mapped with client offset (100, 38)
    let _ = session.capture().expect("capture ok");
    let ok = session.dispatch_tap(500.0, 300.0);
    assert_eq!(ok.status, InputDispatchStatus::Accepted);
    assert_eq!(backend.tap_count(), 1);
    assert_eq!(
        backend.taps.lock().unwrap()[0],
        MappedPcPoint {
            client_x: 500,
            client_y: 300,
            desktop_x: 600,
            desktop_y: 338,
        }
    );

    // 2. User switches to another window (Unfocused in ForegroundOnly mode) -> MUST drop
    let mut unfocused = base_metrics.clone();
    unfocused.window_state.focus = WindowFocus::Unfocused;
    backend.set_metrics(unfocused.clone());
    let dropped_focus = session.dispatch_tap(500.0, 300.0);
    assert_eq!(dropped_focus.status, InputDispatchStatus::Dropped);
    assert_eq!(dropped_focus.detail.as_deref(), Some("window_not_focused"));
    assert_eq!(backend.tap_count(), 1);

    // 3. BackgroundSupported mode allows unfocused clicks (e.g. PostMessage)
    let mut bg = unfocused;
    bg.input_mode = PcInputMode::BackgroundSupported;
    backend.set_metrics(bg);
    assert_eq!(
        session.dispatch_tap(500.0, 300.0).status,
        InputDispatchStatus::Accepted
    );
    assert_eq!(backend.tap_count(), 2);

    // 4. Minimized window -> MUST drop even in BackgroundSupported mode & supervisor reports Degraded
    let mut minimized = base_metrics;
    minimized.input_mode = PcInputMode::BackgroundSupported;
    minimized.window_state.visibility = WindowVisibility::Minimized;
    minimized.window_state.minimized = Some(true);
    backend.set_metrics(minimized);
    let dropped_min = session.dispatch_tap(500.0, 300.0);
    assert_eq!(dropped_min.status, InputDispatchStatus::Dropped);
    assert_eq!(dropped_min.detail.as_deref(), Some("window_not_visible"));
    assert_eq!(backend.tap_count(), 2);
    assert_eq!(session.supervise().state, SurfaceAvailability::Degraded);
}

#[test]
fn black_frame_detection_and_cancel_barrier_work_end_to_end() {
    let black = solid_frame("blank", 1920, 1080, [0, 0, 0, 255]);
    let dark_ui = solid_frame("dark-ui", 1920, 1080, [18, 22, 28, 255]);
    assert!(is_frame_all_black(&black));
    assert!(!is_frame_all_black(&dark_ui));

    let metrics = PcWindowMetrics {
        window_id: "hwnd:0x2002".to_string(),
        title: "Arknights PC".to_string(),
        client_rect: PcClientRect::new(0, 0, 2560, 1440, 144),
        window_state: WindowState {
            visibility: WindowVisibility::Visible,
            focus: WindowFocus::Focused,
            minimized: Some(false),
        },
        input_mode: PcInputMode::ForegroundOnly,
        key_input_supported: false,
    };

    let backend = Arc::new(FakePcBackend::new(metrics, dark_ui));
    let session = PcWindowRuntimeProvider::new("hwnd:0x2002", backend.clone())
        .open()
        .expect("open");

    let _ = session.capture().expect("normal capture");
    let healthy = session.supervise();
    assert_eq!(healthy.state, SurfaceAvailability::Ready);
    assert_eq!(healthy.black_frame, Some(false));

    // Occluded/blank capture -> Supervisor immediately flags black_frame = Some(true) + Degraded
    backend.set_frame(black);
    let _ = session.capture().expect("black capture");
    let degraded = session.supervise();
    assert_eq!(degraded.state, SurfaceAvailability::Degraded);
    assert_eq!(degraded.black_frame, Some(true));

    // Stop barrier blocks both capture and tap until clear_cancel()
    session.cancel_inflight();
    assert!(session.capture().is_err());
    assert_eq!(
        session.dispatch_tap(100.0, 100.0).status,
        InputDispatchStatus::Dropped
    );
    assert_eq!(session.supervise().state, SurfaceAvailability::Cancelled);

    session.clear_cancel();
    assert!(session.capture().is_ok());
}
