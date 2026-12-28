use std::ffi::OsString;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use maa_types::error::{MaaCode, MaaError};
use serde_json::json;

use crate::surface::InputDispatchResult;

/// Cancellation token shared with in-flight adb child processes (M1-A4).
/// `cancel()` sets the flag and kills every registered child; `reset()` clears the flag
/// before a new run or standalone call. Children registered after cancel see the flag
/// immediately and are killed rather than blocking up to the timeout.
#[derive(Default)]
pub(super) struct CancelToken {
    cancelled: AtomicBool,
    procs: Mutex<Vec<Arc<ChildSlot>>>,
}

struct ChildSlot {
    child: Mutex<Option<Child>>,
}

impl ChildSlot {
    fn kill(&self) {
        let mut guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut child) = guard.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl CancelToken {
    pub(super) fn reset(&self) {
        self.cancelled.store(false, Ordering::SeqCst);
    }

    pub(super) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn register(&self, slot: Arc<ChildSlot>) {
        self.procs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(slot);
    }

    fn unregister(&self, slot: &Arc<ChildSlot>) {
        self.procs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|candidate| !Arc::ptr_eq(candidate, slot));
    }

    pub(super) fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let slots: Vec<Arc<ChildSlot>> =
            self.procs.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for slot in slots {
            slot.kill();
        }
    }
}

/// Build an argv vector for adb. Serial, if any, always precedes the subcommand.
pub(crate) fn build_adb_args(serial: Option<&str>, args: &[&str]) -> Vec<OsString> {
    let mut argv: Vec<OsString> = Vec::with_capacity(args.len() + 2);
    if let Some(serial) = serial {
        argv.push(OsString::from("-s"));
        argv.push(OsString::from(serial));
    }
    for a in args {
        argv.push(OsString::from(a));
    }
    argv
}

/// Validate raw PNG bytes and decode them into RGBA8, rejecting wrong frame sizes.
pub(crate) fn decode_screenshot(
    raw: &[u8],
    expected: Option<(u32, u32)>,
) -> Result<(u32, u32, Vec<u8>), MaaError> {
    const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if raw.len() < 24 || raw[..8] != PNG_SIG || &raw[12..16] != b"IHDR" {
        return Err(MaaError::new(
            MaaCode::DeviceError,
            format!(
                "screenshot bytes are not a valid PNG ({} bytes; expected raw binary `adb exec-out screencap -p` stdout without CRLF translation)",
                raw.len()
            ),
        ));
    }
    let w = u32::from_be_bytes([raw[16], raw[17], raw[18], raw[19]]);
    let h = u32::from_be_bytes([raw[20], raw[21], raw[22], raw[23]]);
    if w == 0 || h == 0 || w > 16_384 || h > 16_384 {
        return Err(MaaError::new(
            MaaCode::DeviceError,
            format!("screenshot has invalid IHDR dimensions {w}x{h}"),
        ));
    }
    if let Some((ew, eh)) = expected {
        if (w, h) != (ew, eh) {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                format!(
                    "unsupported screenshot size {w}x{h}; expected {ew}x{eh}. M1-A rejects non-{ew}x{eh} frames; set the emulator resolution to {ew}x{eh} (landscape) before running"
                ),
            )
            .retriable(false)
            .context(json!({"actual": [w, h], "expected": [ew, eh]})));
        }
    }
    let img = image::load_from_memory_with_format(raw, image::ImageFormat::Png).map_err(|e| {
        MaaError::new(
            MaaCode::DeviceError,
            format!(
                "screenshot PNG decode failed ({} bytes; check for CRLF/text pipe corruption): {e}",
                raw.len()
            ),
        )
    })?;
    let rgba = img.into_rgba8();
    if rgba.dimensions() != (w, h) {
        return Err(MaaError::new(
            MaaCode::DeviceError,
            format!(
                "decoded screenshot size {}x{} differs from IHDR {w}x{h}",
                rgba.width(),
                rgba.height()
            ),
        ));
    }
    Ok((w, h, rgba.into_raw()))
}

#[derive(Debug)]
pub(super) struct RawOutput {
    pub(super) success: bool,
    pub(super) code: Option<i32>,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
}

impl RawOutput {
    pub(super) fn stderr_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stderr).to_string()
    }
}

#[derive(Debug)]
pub(super) enum ProcError {
    Spawn(String),
    Timeout(u64),
    CancelledBeforeSpawn,
    CancelledAfterSpawn,
    Wait(String),
}

impl std::fmt::Display for ProcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProcError::Spawn(e) => write!(f, "spawn failed: {e}"),
            ProcError::Timeout(ms) => write!(f, "adb command timed out after {ms} ms"),
            ProcError::CancelledBeforeSpawn => write!(f, "adb command cancelled before spawn"),
            ProcError::CancelledAfterSpawn => write!(f, "adb command cancelled"),
            ProcError::Wait(e) => write!(f, "wait failed: {e}"),
        }
    }
}

pub(super) fn clamp_error_dispatch(error: &MaaError) -> InputDispatchResult {
    let reason = error
        .context
        .get("reason_code")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("invalid_coordinates");
    InputDispatchResult::dropped(reason)
}

fn adb_permission_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "permission denied",
        "not allowed",
        "unauthorized",
        "operation not permitted",
        "securityexception",
        "access denied",
        "no permission",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

fn adb_ambiguous_write_failure(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "broken pipe",
        "connection reset",
        "error: closed",
        "closed pipe",
        "transport error",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

/// Map an `adb shell input` subprocess failure to the structured input status by phase:
/// spawn failure happened before any bytes could be written (Dropped); timeout/cancel/wait
/// failure happened after the command was launched (Unknown, conservative); permission errors
/// are explicit PermissionDenied; a clean non-zero exit without a permission/ambiguous signal
/// means the injection command did not run (Dropped).
pub(super) fn adb_input_proc_error_result(action: &str, error: ProcError) -> InputDispatchResult {
    match error {
        ProcError::Spawn(e) => {
            InputDispatchResult::dropped(format!("{action}_spawn_failed_before_write: {e}"))
        }
        ProcError::Timeout(ms) => {
            InputDispatchResult::unknown(format!("{action}_timeout_after_spawn: {ms}ms"))
        }
        ProcError::CancelledBeforeSpawn => {
            InputDispatchResult::dropped(format!("{action}_cancelled_before_spawn"))
        }
        ProcError::CancelledAfterSpawn => {
            InputDispatchResult::unknown(format!("{action}_cancelled_after_spawn"))
        }
        ProcError::Wait(e) => {
            InputDispatchResult::unknown(format!("{action}_wait_failed_after_spawn: {e}"))
        }
    }
}

pub(super) fn adb_input_output_result(action: &str, out: &RawOutput) -> InputDispatchResult {
    if out.success {
        return InputDispatchResult::accepted();
    }
    let stderr = out.stderr_lossy();
    if adb_permission_error(&stderr) {
        return InputDispatchResult::permission_denied(format!(
            "{action}_permission_denied: {}",
            stderr.trim()
        ));
    }
    if adb_ambiguous_write_failure(&stderr) {
        return InputDispatchResult::unknown(format!(
            "{action}_write_interrupted: {}",
            stderr.trim()
        ));
    }
    InputDispatchResult::dropped(format!(
        "{action}_failed_before_write(exit {:?}): {}",
        out.code,
        stderr.trim()
    ))
}

pub(super) fn configure_command(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

pub(super) fn run_process_cancelable(
    program: &Path,
    args: &[OsString],
    timeout_ms: u64,
    cancel: Option<&CancelToken>,
) -> Result<RawOutput, ProcError> {
    if let Some(token) = cancel {
        if token.is_cancelled() {
            return Err(ProcError::CancelledBeforeSpawn);
        }
    }
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_command(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| ProcError::Spawn(format!("{program:?}: {e}")))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ProcError::Spawn("no stdout pipe".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| ProcError::Spawn("no stderr pipe".into()))?;
    let out_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let mut pipe = stdout;
        let _ = pipe.read_to_end(&mut buf);
        buf
    });
    let err_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let mut pipe = stderr;
        let _ = pipe.read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1));
    if let Some(token) = cancel {
        let slot = Arc::new(ChildSlot {
            child: Mutex::new(Some(child)),
        });
        token.register(slot.clone());
        if token.is_cancelled() {
            slot.kill();
        }
        loop {
            enum Step {
                Exited(ExitStatus),
                Running,
                Cancelled,
                Failed(String),
            }
            let step = {
                let mut guard = slot.child.lock().unwrap_or_else(|e| e.into_inner());
                match guard.as_mut() {
                    None => Step::Cancelled,
                    Some(proc) => match proc.try_wait() {
                        Ok(Some(st)) => {
                            *guard = None;
                            Step::Exited(st)
                        }
                        Ok(None) => Step::Running,
                        Err(e) => {
                            let _ = proc.kill();
                            let _ = proc.wait();
                            *guard = None;
                            Step::Failed(e.to_string())
                        }
                    },
                }
            };
            match step {
                Step::Exited(st) => {
                    token.unregister(&slot);
                    let stdout = out_thread.join().unwrap_or_default();
                    let stderr = err_thread.join().unwrap_or_default();
                    return Ok(RawOutput {
                        success: st.success(),
                        code: st.code(),
                        stdout,
                        stderr,
                    });
                }
                Step::Cancelled => {
                    token.unregister(&slot);
                    return Err(ProcError::CancelledAfterSpawn);
                }
                Step::Failed(e) => {
                    token.unregister(&slot);
                    return Err(ProcError::Wait(e));
                }
                Step::Running => {
                    if token.is_cancelled() {
                        slot.kill();
                    } else if Instant::now() >= deadline {
                        slot.kill();
                        token.unregister(&slot);
                        return Err(ProcError::Timeout(timeout_ms));
                    } else {
                        thread::sleep(Duration::from_millis(5));
                    }
                }
            }
        }
    }

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ProcError::Timeout(timeout_ms));
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ProcError::Wait(e.to_string()));
            }
        }
    };
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    Ok(RawOutput {
        success: status.success(),
        code: status.code(),
        stdout,
        stderr,
    })
}
