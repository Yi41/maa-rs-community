use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::process::{configure_command, CancelToken};
use super::TouchBackend;

pub(super) const REMOTE_MINITOUCH: &str = "/data/local/tmp/maa-minitouch";
pub(super) const REMOTE_MAATOUCH: &str = "/data/local/tmp/maa-maatouch";
pub(super) const MINITOUCH_BANNER_TIMEOUT_MS: u64 = 2500;

pub(super) struct TouchState {
    pub(super) initialized: bool,
    pub(super) backend: TouchBackend,
    pub(super) fallback_reason: Option<String>,
    pub(super) abi: Option<String>,
    pub(super) session: Option<MinitouchSession>,
}

pub(super) fn fallback_touch(st: &mut TouchState, reason: String) {
    st.session.take();
    st.backend = TouchBackend::AdbInput;
    st.fallback_reason = Some(reason);
}

/// ABI → path relative to `resource/minitouch`.
pub(crate) fn minitouch_binary_for_abi(abi: &str) -> Option<&'static str> {
    match abi.trim() {
        "arm64-v8a" => Some("arm64-v8a/minitouch"),
        "armeabi-v7a" => Some("armeabi-v7a/minitouch"),
        "armeabi" => Some("armeabi/minitouch"),
        "x86" => Some("x86/minitouch"),
        "x86_64" => Some("x86_64/minitouch"),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MinitouchBanner {
    pub max_x: i64,
    pub max_y: i64,
    pub max_pressure: i64,
}

/// Parse minitouch startup banner lines (`v`, `^`, `$`). Both `^` and `$` are required.
pub(crate) fn parse_minitouch_banner(lines: &[String]) -> Result<MinitouchBanner, String> {
    let mut control: Option<(i64, i64, i64)> = None;
    let mut saw_pressure = false;
    for line in lines {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix('^') {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() < 4 {
                return Err(format!("malformed ^ banner line: `{line}`"));
            }
            let _max_contacts = parts[0]
                .parse::<i64>()
                .map_err(|_| format!("bad max_contacts in `{line}`"))?;
            let a = parts[1]
                .parse::<i64>()
                .map_err(|_| format!("bad dimension in `{line}`"))?;
            let b = parts[2]
                .parse::<i64>()
                .map_err(|_| format!("bad dimension in `{line}`"))?;
            let pressure = parts[3]
                .parse::<i64>()
                .map_err(|_| format!("bad max_pressure in `{line}`"))?;
            if a <= 0 || b <= 0 || pressure <= 0 {
                return Err(format!("non-positive banner values in `{line}`"));
            }
            // Preserve raw touch-sensor axis ranges (`max_x`, `max_y`) so coordinate scaling can
            // rotate landscape/portrait surface coordinates accurately onto portrait touch panels.
            control = Some((a, b, pressure));
        } else if line.starts_with('$') {
            saw_pressure = true;
        }
    }
    let (max_x, max_y, max_pressure) =
        control.ok_or_else(|| "missing ^ control line in minitouch banner".to_string())?;
    if !saw_pressure {
        return Err("missing $ pressure line in minitouch banner".to_string());
    }
    Ok(MinitouchBanner {
        max_x,
        max_y,
        max_pressure,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum MinitouchWriteError {
    /// The process was already gone before any bytes were written; fallback to adb input is safe.
    BeforeWrite(String),
    /// Writing/flushing the touch command failed after entering the write phase; the target may
    /// have received part of the gesture, so this must be reported as Unknown (never fallback).
    AfterWrite(String),
}

impl std::fmt::Display for MinitouchWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MinitouchWriteError::BeforeWrite(e) | MinitouchWriteError::AfterWrite(e) => {
                f.write_str(e)
            }
        }
    }
}

pub(super) struct MinitouchSession {
    pub(super) child: Child,
    pub(super) stdin: Box<dyn Write + Send>,
    pub(super) max_x: i64,
    pub(super) max_y: i64,
    pub(super) max_pressure: i64,
    pub(super) label: &'static str,
}

#[derive(Debug)]
pub(super) enum TouchInitError {
    Cancelled(String),
    Failed(String),
}

impl MinitouchSession {
    pub(super) fn start(
        program: &Path,
        args: &[OsString],
        label: &'static str,
        timeout_ms: u64,
        cancel: &CancelToken,
    ) -> Result<Self, TouchInitError> {
        if cancel.is_cancelled() {
            return Err(TouchInitError::Cancelled(format!(
                "{label}_cancelled_before_spawn"
            )));
        }
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_command(&mut cmd);
        let mut child = cmd
            .spawn()
            .map_err(|e| TouchInitError::Failed(format!("spawn_failed: {e}")))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| TouchInitError::Failed("spawn_failed: no stdin pipe".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| TouchInitError::Failed("spawn_failed: no stdout pipe".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| TouchInitError::Failed("spawn_failed: no stderr pipe".to_string()))?;

        let (tx, rx) = mpsc::channel::<Result<MinitouchBanner, String>>();
        let err_buf = Arc::new(Mutex::new(String::new()));
        let err_buf_reader = Arc::clone(&err_buf);
        thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                let mut guard = err_buf_reader.lock().unwrap_or_else(|e| e.into_inner());
                if guard.len() < 2048 {
                    guard.push_str(&line);
                    guard.push('\n');
                }
            }
        });
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            let mut lines: Vec<String> = Vec::new();
            let mut sent = false;
            for line in reader.lines().map_while(Result::ok) {
                if !sent {
                    lines.push(line);
                    let trimmed = lines.last().map(|s| s.trim()).unwrap_or("");
                    if trimmed.starts_with('$') {
                        let parsed = parse_minitouch_banner(&lines);
                        let _ = tx.send(parsed);
                        sent = true;
                    }
                }
                // Keep draining stdout after the banner so the remote process never blocks.
            }
            if !sent {
                let _ = tx.send(Err("process exited before banner completed".to_string()));
            }
        });

        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            if cancel.is_cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(TouchInitError::Cancelled(format!("{label}_cancelled")));
            }
            let now = Instant::now();
            if now >= deadline {
                let err = err_buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let _ = child.kill();
                let _ = child.wait();
                return Err(TouchInitError::Failed(format!(
                    "{label}_banner_timeout after {timeout_ms} ms; stderr={}",
                    err.trim()
                )));
            }
            let slice = deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(25));
            match rx.recv_timeout(slice) {
                Ok(Ok(banner)) => {
                    if cancel.is_cancelled() {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(TouchInitError::Cancelled(format!("{label}_cancelled")));
                    }
                    return Ok(Self {
                        child,
                        stdin: Box::new(stdin),
                        max_x: banner.max_x,
                        max_y: banner.max_y,
                        max_pressure: banner.max_pressure,
                        label,
                    });
                }
                Ok(Err(e)) => {
                    let err = err_buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(TouchInitError::Failed(format!(
                        "{label}_banner_invalid: {e}; stderr={}",
                        err.trim()
                    )));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let err = err_buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(TouchInitError::Failed(format!(
                        "{label}_banner_disconnected; stderr={}",
                        err.trim()
                    )));
                }
            }
        }
    }

    fn scale(&self, x: i64, y: i64, screen_bounds: (i64, i64)) -> (i64, i64) {
        scale_to_minitouch(
            x,
            y,
            screen_bounds.0,
            screen_bounds.1,
            self.max_x,
            self.max_y,
        )
    }

    fn write_cmd(&mut self, text: &str) -> Result<(), MinitouchWriteError> {
        self.stdin
            .write_all(text.as_bytes())
            .and_then(|_| self.stdin.flush())
            .map_err(|e| MinitouchWriteError::AfterWrite(format!("write: {e}")))
    }

    fn check_alive_before_write(&mut self) -> Result<(), MinitouchWriteError> {
        match self.child.try_wait() {
            Ok(Some(status)) => Err(MinitouchWriteError::BeforeWrite(format!(
                "process_exited: {status}"
            ))),
            Ok(None) => Ok(()),
            Err(e) => Err(MinitouchWriteError::BeforeWrite(format!(
                "process_check_failed: {e}"
            ))),
        }
    }

    pub(super) fn tap(
        &mut self,
        x: i64,
        y: i64,
        screen_bounds: (i64, i64),
    ) -> Result<(), MinitouchWriteError> {
        self.check_alive_before_write()?;
        let (px, py) = self.scale(x, y, screen_bounds);
        let pressure = 1_i64;
        let cmd = format!("d 0 {px} {py} {pressure}\nc\nw 12\nu 0\nc\n");
        self.write_cmd(&cmd)
    }

    pub(super) fn swipe(
        &mut self,
        from: (i64, i64),
        to: (i64, i64),
        duration_ms: u64,
        screen_bounds: (i64, i64),
        cancel: &CancelToken,
    ) -> Result<(), MinitouchWriteError> {
        self.check_alive_before_write()?;
        let (x1, y1) = self.scale(from.0, from.1, screen_bounds);
        let (x2, y2) = self.scale(to.0, to.1, screen_bounds);
        let pressure = 1_i64;
        let steps: u64 = 6;
        let wait = (duration_ms / (steps + 1)).max(1);
        let mut cmd = format!("d 0 {x1} {y1} {pressure}\nc\n");
        for i in 1..=steps {
            let t = i as f64 / steps as f64;
            let px = x1 + ((x2 - x1) as f64 * t).round() as i64;
            let py = y1 + ((y2 - y1) as f64 * t).round() as i64;
            cmd.push_str(&format!("m 0 {px} {py} {pressure}\nc\nw {wait}\n"));
        }
        cmd.push_str("u 0\nc\n");
        self.write_cmd(&cmd)?;

        // Match synchronous `adb shell input swipe` completion semantics by waiting for the
        // remote minitouch wait steps in short cancel-aware slices.
        let total_wait = Duration::from_millis(steps.saturating_mul(wait));
        let deadline = Instant::now() + total_wait;
        loop {
            if cancel.is_cancelled() {
                return Err(MinitouchWriteError::AfterWrite(
                    "minitouch_swipe_cancelled_after_write".to_string(),
                ));
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let slice = deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(10));
            thread::sleep(slice);
        }
        Ok(())
    }
}

impl Drop for MinitouchSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(crate) fn scale_to_minitouch(
    x: i64,
    y: i64,
    screen_w: i64,
    screen_h: i64,
    max_x: i64,
    max_y: i64,
) -> (i64, i64) {
    let scale_axis = |v: i64, dim: i64, max: i64| -> i64 {
        if dim > 0 {
            (v as f64 * max as f64 / dim as f64).round() as i64
        } else {
            v
        }
    };
    let screen_landscape = screen_w > screen_h;
    let sensor_portrait = max_x < max_y;
    let (sx, sy) = if screen_landscape && sensor_portrait {
        // Standard Android ROTATION_90 landscape screen mapped onto a portrait touch sensor:
        // screen +X -> sensor +Y, screen +Y -> sensor -X (inverted from max_x).
        let sx = max_x - scale_axis(y, screen_h, max_x);
        let sy = scale_axis(x, screen_w, max_y);
        (sx, sy)
    } else if !screen_landscape && screen_w < screen_h && max_x > max_y {
        // Portrait screen mapped onto a landscape touch sensor.
        let sx = scale_axis(y, screen_h, max_x);
        let sy = max_y - scale_axis(x, screen_w, max_y);
        (sx, sy)
    } else {
        (
            scale_axis(x, screen_w, max_x),
            scale_axis(y, screen_h, max_y),
        )
    };
    (sx.clamp(0, max_x), sy.clamp(0, max_y))
}

impl std::fmt::Debug for MinitouchSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MinitouchSession")
            .field("label", &self.label)
            .field("max_x", &self.max_x)
            .field("max_y", &self.max_y)
            .field("max_pressure", &self.max_pressure)
            .finish()
    }
}
