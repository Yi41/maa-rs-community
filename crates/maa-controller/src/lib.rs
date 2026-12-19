//! Controllers: device I/O abstraction, Mock controller (offline tests), and
//! the ADB controller (M1-A1: raw-byte screenshots + minitouch/maatouch/adb-input touch).

pub mod adb;

pub use adb::{
    AdbConfig, AdbController, CaptureMetrics, TouchBackend, TouchMode, BASELINE_HEIGHT,
    BASELINE_WIDTH,
};

use std::collections::VecDeque;
use std::sync::Mutex;

use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;

pub trait Controller: Send + Sync {
    fn is_connected(&self) -> bool;
    /// Establishes the device session. Default is a no-op for scripted controllers.
    fn connect(&self) -> Result<(), MaaError> {
        Ok(())
    }
    /// Ends the device session. Default is a no-op for scripted controllers.
    fn disconnect(&self) {}
    /// Captures the current screen. Implementations must be blocking & cheap to call.
    fn capture(&self) -> Result<Frame, MaaError>;
    /// Clicks at screen coordinates (pixels).
    fn click(&self, x: f64, y: f64) -> Result<(), MaaError>;
    /// Swipes on screen coordinates (pixels).
    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration_ms: u64) -> Result<(), MaaError>;
    /// Requests cancellation of any in-flight blocking device call (M1-A4 task.stop / disconnect).
    /// Implementations must unblock capture/click/swipe promptly; new calls are rejected with
    /// DeviceError until `clear_cancel()` is called.
    fn cancel_inflight(&self) {}
    /// Clears a previous `cancel_inflight()` before a new run or standalone screenshot.
    fn clear_cancel(&self) {}
}

/// Mock controller driven by scripted frames and click recording.
/// `(from, to, duration_ms)` recorded swipe.
pub type SwipeRecord = ((f64, f64), (f64, f64), u64);

pub struct MockController {
    state: Mutex<MockState>,
}

struct MockState {
    connected: bool,
    frames: VecDeque<Frame>,
    last_frame: Option<Frame>,
    clicks: Vec<(f64, f64)>,
    swipes: Vec<SwipeRecord>,
    fail_capture: bool,
    fail_click: bool,
    fail_click_after: Option<usize>,
}

impl MockController {
    pub fn new(frames: Vec<Frame>) -> Self {
        Self {
            state: Mutex::new(MockState {
                connected: true,
                frames: frames.into(),
                last_frame: None,
                clicks: Vec::new(),
                swipes: Vec::new(),
                fail_capture: false,
                fail_click: false,
                fail_click_after: None,
            }),
        }
    }

    pub fn push_frame(&self, frame: Frame) {
        self.state.lock().unwrap().frames.push_back(frame);
    }

    pub fn set_connected(&self, connected: bool) {
        self.state.lock().unwrap().connected = connected;
    }

    pub fn set_fail_capture(&self, fail: bool) {
        self.state.lock().unwrap().fail_capture = fail;
    }

    pub fn set_fail_click(&self, fail: bool) {
        self.state.lock().unwrap().fail_click = fail;
    }

    /// Fail clicks once `n` successful clicks have already been recorded (fault injection).
    pub fn set_fail_click_after(&self, n: usize) {
        self.state.lock().unwrap().fail_click_after = Some(n);
    }

    pub fn clicks(&self) -> Vec<(f64, f64)> {
        self.state.lock().unwrap().clicks.clone()
    }

    pub fn swipes(&self) -> Vec<SwipeRecord> {
        self.state.lock().unwrap().swipes.clone()
    }
}

impl Default for MockController {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl Controller for MockController {
    fn is_connected(&self) -> bool {
        self.state.lock().unwrap().connected
    }

    fn connect(&self) -> Result<(), MaaError> {
        self.state.lock().unwrap().connected = true;
        Ok(())
    }

    fn disconnect(&self) {
        self.state.lock().unwrap().connected = false;
    }

    fn capture(&self) -> Result<Frame, MaaError> {
        let mut st = self.state.lock().unwrap();
        if !st.connected {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "mock controller disconnected",
            ));
        }
        if st.fail_capture {
            return Err(MaaError::new(MaaCode::DeviceError, "mock capture failure"));
        }
        if let Some(f) = st.frames.pop_front() {
            st.last_frame = Some(f.clone());
            return Ok(f);
        }
        st.last_frame
            .clone()
            .ok_or_else(|| MaaError::new(MaaCode::DeviceError, "mock controller has no frames"))
    }

    fn click(&self, x: f64, y: f64) -> Result<(), MaaError> {
        let mut st = self.state.lock().unwrap();
        if !st.connected {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "mock controller disconnected",
            ));
        }
        if st.fail_click {
            return Err(MaaError::new(MaaCode::DeviceError, "mock click failure"));
        }
        if let Some(after) = st.fail_click_after {
            if st.clicks.len() >= after {
                return Err(MaaError::new(MaaCode::DeviceError, "mock click failure"));
            }
        }
        st.clicks.push((x, y));
        Ok(())
    }

    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration_ms: u64) -> Result<(), MaaError> {
        let mut st = self.state.lock().unwrap();
        if !st.connected {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "mock controller disconnected",
            ));
        }
        st.swipes.push((from, to, duration_ms));
        Ok(())
    }
}
