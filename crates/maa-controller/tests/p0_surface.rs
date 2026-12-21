//! P0 Runtime Surface compatibility increments: read-only surfaces reject writes explicitly,
//! coordinate bounds are rejected (not clamped), and Frame optional fields deserialize from
//! legacy JSON.

use std::sync::Arc;

use maa_controller::{
    validate_surface_point, FrameSource, FrameSourceHealth, InputDispatchResult,
    InputDispatchStatus, InputSink, Supervisor, SupervisorReport, SurfaceCapabilities, SurfaceInfo,
    SurfaceLifecycle, SurfaceSession,
};
use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::{Frame, FrameTimebase};
use serde_json::json;

struct NoFrames;
impl FrameSource for NoFrames {
    fn capture(&self) -> Result<Frame, MaaError> {
        Err(MaaError::new(
            MaaCode::InvalidState,
            "read-only test surface",
        ))
    }
    fn health(&self) -> FrameSourceHealth {
        FrameSourceHealth::default()
    }
}
struct NoSupervisor;
impl Supervisor for NoSupervisor {
    fn supervise(&self) -> SupervisorReport {
        SupervisorReport::disconnected()
    }
}
struct NoLifecycle;
impl SurfaceLifecycle for NoLifecycle {
    fn is_connected(&self) -> bool {
        true
    }
}

#[test]
fn read_only_surface_rejects_writes_as_unsupported() {
    let info = SurfaceInfo {
        surface_id: "test:ro".into(),
        provider: "mock".into(),
        address: None,
        geometry: maa_controller::SurfaceGeometry::baseline(),
        capabilities: SurfaceCapabilities::default(),
    };
    let session = SurfaceSession::new_read_only(
        info,
        Arc::new(NoFrames),
        Arc::new(NoSupervisor),
        Arc::new(NoLifecycle),
    );
    assert!(!session.has_input());
    assert!(!session.info().capabilities.writable);
    let r = session.dispatch_tap(100.0, 100.0);
    assert_eq!(r.status, InputDispatchStatus::Unsupported);
    assert_eq!(r.detail.as_deref(), Some("surface_not_writable"));
    let swipe = session.dispatch_swipe((10.0, 10.0), (20.0, 20.0), 10);
    assert_eq!(swipe.status, InputDispatchStatus::Unsupported);
    assert_eq!(swipe.detail.as_deref(), Some("surface_not_writable"));
    let key = session.dispatch_key("home");
    assert_eq!(key.status, InputDispatchStatus::Unsupported);
    assert_eq!(key.detail.as_deref(), Some("surface_not_writable"));
    let legacy = session.tap(100.0, 100.0);
    assert!(legacy.is_err());
    assert!(session.swipe((10.0, 10.0), (20.0, 20.0), 10).is_err());
    assert!(session.key("home").is_err());
    // Explicit structured result exists even through the legacy InputSink object.
    let via_trait: &dyn InputSink = &session;
    assert_eq!(
        via_trait.dispatch_tap(1.0, 1.0).status,
        InputDispatchStatus::Unsupported
    );
}

#[test]
fn coordinates_out_of_bounds_are_rejected_not_clamped() {
    let geom = maa_controller::SurfaceGeometry::baseline();
    assert!(validate_surface_point(0.0, 0.0, &geom).is_ok());
    assert!(validate_surface_point(1279.0, 719.0, &geom).is_ok());
    assert_eq!(
        validate_surface_point(1280.0, 10.0, &geom).unwrap_err(),
        "point_out_of_bounds"
    );
    assert_eq!(
        validate_surface_point(-1.0, 10.0, &geom).unwrap_err(),
        "point_out_of_bounds"
    );
    assert_eq!(
        validate_surface_point(f64::NAN, 10.0, &geom).unwrap_err(),
        "point_not_finite"
    );
    assert_eq!(
        validate_surface_point(f64::INFINITY, 10.0, &geom).unwrap_err(),
        "point_not_finite"
    );
    assert_eq!(
        validate_surface_point(f64::NEG_INFINITY, 10.0, &geom).unwrap_err(),
        "point_not_finite"
    );
    // Legacy controller surface still exposes structured dispatch and rejects bounds.
    let controller = Arc::new(maa_controller::MockController::new(vec![]));
    let session = SurfaceSession::from_controller("mock", None, controller);
    let r = session.dispatch_tap(5000.0, 10.0);
    assert_eq!(r.status, InputDispatchStatus::Dropped);
    assert_eq!(r.detail.as_deref(), Some("point_out_of_bounds"));
    let inf = session.dispatch_tap(f64::INFINITY, 10.0);
    assert_eq!(inf.status, InputDispatchStatus::Dropped);
    assert_eq!(inf.detail.as_deref(), Some("point_not_finite"));
    let inf_swipe = session.dispatch_swipe((0.0, 0.0), (10.0, f64::INFINITY), 10);
    assert_eq!(inf_swipe.status, InputDispatchStatus::Dropped);
    assert_eq!(inf_swipe.detail.as_deref(), Some("point_not_finite"));
    assert_eq!(
        session.info().capabilities.timebase,
        FrameTimebase::Monotonic
    );
    assert!(session.info().capabilities.writable);
    let accepted = InputDispatchResult::accepted();
    assert!(accepted.is_accepted());
    assert_eq!(
        InputDispatchResult::unknown("x").status,
        InputDispatchStatus::Unknown
    );
    let _ = json!({"status": accepted});
}

#[test]
fn legacy_frame_json_and_capabilities_deserialize_with_defaults() {
    let legacy = json!({
        "id": "f-legacy",
        "width": 1280,
        "height": 720,
        "rgba": [],
        "captured_at": "2026-01-01T00:00:00Z"
    });
    let frame: Frame = serde_json::from_value(legacy).unwrap();
    assert_eq!(frame.id, "f-legacy");
    assert_eq!(frame.timebase, FrameTimebase::Monotonic);
    assert!(frame.media_pts_ns.is_none());
    assert!(frame.frame_index.is_none());
    assert!(frame.dpi_scale.is_none());
    assert!(frame.health_flags.is_empty());

    let caps: SurfaceCapabilities = serde_json::from_value(json!({
        "capture": true,
        "input_tap": true,
        "input_swipe": true,
        "input_key": false,
        "supervisor": true
    }))
    .unwrap();
    assert!(caps.writable);
    assert!(!caps.supports_background_input);
    assert_eq!(caps.timebase, FrameTimebase::Monotonic);
}
