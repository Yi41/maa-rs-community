//! Windows desktop window backend (`PcWindowBackend`) and cross-platform Win32 helpers.
//!
//! Pure coordinate/pixel/selector math lives outside `#[cfg(target_os = "windows")]` so it is
//! continuously unit-tested on Linux as well as Windows. All Win32 FFI calls are isolated in the
//! `win32_impl` submodule behind RAII GDI guards so handles never leak on error paths.

use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;

use crate::pc_window::PcInputMode;
use serde_json::json;

/// Enable Per-Monitor V2 DPI awareness once per process on Windows so Win32 client-rect
/// queries (`GetClientRect`, `ClientToScreen`, `GetDpiForWindow`) and `SendInput` virtual-desktop
/// coordinates operate in true physical pixels rather than DWM-virtualized 96 DPI coordinates.
///
/// Safe to call multiple times from any thread; returns `false` on non-Windows targets or if
/// Windows rejected the call (for example when DPI awareness was already configured by a host
/// manifest or earlier call).
pub fn ensure_windows_dpi_awareness() -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::sync::OnceLock;
        use windows_sys::Win32::UI::HiDpi::{
            SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        static DPI_INIT: OnceLock<bool> = OnceLock::new();
        *DPI_INIT.get_or_init(|| {
            // SAFETY: `SetProcessDpiAwarenessContext` takes a predefined pseudo-handle constant
            // and is process-wide; calling it once via `OnceLock` is thread-safe and never panics.
            unsafe {
                SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) != 0
            }
        })
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// Default mouse-button press dwell duration (ms) between DOWN and UP in `send_tap`.
/// Prevents 0 ms single-batch clicks from being dropped by Unity / DirectInput game loops.
pub const DEFAULT_TAP_DWELL_MS: u64 = 28;

/// Default keyboard press dwell duration (ms) between KEYDOWN and KEYUP in `send_key`.
pub const DEFAULT_KEY_DWELL_MS: u64 = 25;

/// Candidate top-level window discovered on the desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Win32WindowCandidate {
    pub hwnd: usize,
    pub title: String,
    pub visible: bool,
    pub client_width: u32,
    pub client_height: u32,
}

/// Deterministic selector for targeting a Windows desktop window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Win32WindowSelector {
    /// Exact native window handle (e.g. `"hwnd:0x1a04"` or `"hwnd:6660"`).
    Hwnd(usize),
    /// Title match (exact case-insensitive preferred, falls back to case-insensitive substring).
    Title(String),
}

impl Win32WindowSelector {
    /// Parse a user-supplied window address or identifier into a [`Win32WindowSelector`].
    pub fn parse(raw: &str) -> Result<Self, MaaError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                "pc_window target address must not be empty (pass `hwnd:0x...` or a window title)",
            )
            .context(json!({ "reason_code": "missing_window_target" })));
        }
        if let Some(rest) = trimmed
            .strip_prefix("hwnd:")
            .or_else(|| trimmed.strip_prefix("HWND:"))
        {
            let rest = rest.trim();
            let parsed =
                if let Some(hex) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
                    usize::from_str_radix(hex, 16)
                } else {
                    rest.parse::<usize>()
                };
            let hwnd = parsed.map_err(|_| {
                MaaError::new(
                    MaaCode::InvalidParams,
                    format!("invalid pc_window hwnd selector `{trimmed}`"),
                )
                .context(json!({ "reason_code": "invalid_window_hwnd", "value": trimmed }))
            })?;
            if hwnd == 0 {
                return Err(MaaError::new(
                    MaaCode::InvalidParams,
                    "pc_window hwnd must be non-zero",
                )
                .context(json!({ "reason_code": "invalid_window_hwnd" })));
            }
            return Ok(Self::Hwnd(hwnd));
        }
        let title = trimmed
            .strip_prefix("title:")
            .or_else(|| trimmed.strip_prefix("TITLE:"))
            .unwrap_or(trimmed)
            .trim();
        if title.is_empty() {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                "pc_window title selector must not be empty",
            )
            .context(json!({ "reason_code": "missing_window_target" })));
        }
        Ok(Self::Title(title.to_string()))
    }

    /// Check whether a live window title still satisfies this selector (case-insensitive substring),
    /// guarding cached `HWND` hits against Windows handle recycling after process restart.
    pub fn matches_title(&self, title: &str) -> bool {
        match self {
            Self::Hwnd(_) => true,
            Self::Title(needle) => {
                let n = needle.trim().to_lowercase();
                !n.is_empty() && title.to_lowercase().contains(&n)
            }
        }
    }
}

/// Deterministically choose a matching window from discovered candidates.
///
/// Priority:
/// 1. Exact HWND match (for [`Win32WindowSelector::Hwnd`]).
/// 2. Exact case-insensitive title match among visible, non-zero-size windows.
/// 3. Case-insensitive substring title match among visible, non-zero-size windows.
pub fn select_window<'a>(
    candidates: &'a [Win32WindowCandidate],
    selector: &Win32WindowSelector,
) -> Result<&'a Win32WindowCandidate, MaaError> {
    match selector {
        Win32WindowSelector::Hwnd(hwnd) => {
            candidates.iter().find(|c| c.hwnd == *hwnd).ok_or_else(|| {
                MaaError::new(
                    MaaCode::NotFound,
                    format!("pc window hwnd:0x{hwnd:x} not found"),
                )
                .context(
                    json!({ "reason_code": "window_not_found", "hwnd": format!("0x{hwnd:x}") }),
                )
            })
        }
        Win32WindowSelector::Title(query) => {
            let needle = query.to_ascii_lowercase();
            let usable =
                |c: &&Win32WindowCandidate| c.visible && c.client_width > 0 && c.client_height > 0;
            if let Some(exact) = candidates
                .iter()
                .filter(usable)
                .find(|c| c.title.to_ascii_lowercase() == needle)
            {
                return Ok(exact);
            }
            if let Some(sub) = candidates
                .iter()
                .filter(usable)
                .find(|c| c.title.to_ascii_lowercase().contains(&needle))
            {
                return Ok(sub);
            }
            Err(MaaError::new(
                MaaCode::NotFound,
                format!("no visible pc window matching title `{query}`"),
            )
            .context(json!({ "reason_code": "window_not_found", "title": query })))
        }
    }
}

/// Snapshot of a visible child window embedded inside a top-level PC window (for example an
/// Android emulator's inner 16:9 render canvas underneath a custom-chrome Qt title/tab bar).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Win32ChildCandidate {
    pub hwnd: usize,
    pub rel_x: i32,
    pub rel_y: i32,
    pub width: u32,
    pub height: u32,
    pub visible: bool,
}

/// Selects an embedded game render child window inside a non-16:9 custom-chrome parent window.
///
/// Safety invariants:
/// - Exact 16:9 parent windows immediately return `None` (zero impact on native 16:9 PC games).
/// - Requires a visible child strictly inside the parent, at least `320x180`, covering `>= 60%`
///   of parent area, and strictly closer to 16:9 aspect ratio than the parent.
pub fn select_embedded_render_child(
    parent_w: u32,
    parent_h: u32,
    children: &[Win32ChildCandidate],
) -> Option<&Win32ChildCandidate> {
    if parent_w < 320 || parent_h < 180 {
        return None;
    }
    if u64::from(parent_w) * 9 == u64::from(parent_h) * 16 {
        return None;
    }
    let parent_area = u64::from(parent_w) * u64::from(parent_h);
    let target_ar = 16.0 / 9.0;
    let parent_err = ((parent_w as f64) / (parent_h as f64) - target_ar).abs();

    let mut best: Option<(&Win32ChildCandidate, f64, u64)> = None;
    for child in children {
        if !child.visible || child.width < 320 || child.height < 180 {
            continue;
        }
        if child.rel_x < 0 || child.rel_y < 0 {
            continue;
        }
        let end_x = (child.rel_x as u64).saturating_add(u64::from(child.width));
        let end_y = (child.rel_y as u64).saturating_add(u64::from(child.height));
        if end_x > u64::from(parent_w) || end_y > u64::from(parent_h) {
            continue;
        }
        if child.width == parent_w && child.height == parent_h {
            continue;
        }
        let area = u64::from(child.width) * u64::from(child.height);
        if area * 5 < parent_area * 3 {
            continue;
        }
        let ar_err = ((child.width as f64) / (child.height as f64) - target_ar).abs();
        if ar_err + 1e-3 >= parent_err {
            continue;
        }
        let replace = match best {
            None => true,
            Some((_, best_err, best_area)) => {
                ar_err + 1e-4 < best_err || ((ar_err - best_err).abs() <= 1e-4 && area > best_area)
            }
        };
        if replace {
            best = Some((child, ar_err, area));
        }
    }
    best.map(|(c, _, _)| c)
}

/// Crops an RGBA [`Frame`] to a validated sub-rectangle `(rel_x, rel_y, width, height)`.
pub fn crop_rgba_subrect(frame: Frame, rel_x: u32, rel_y: u32, width: u32, height: u32) -> Frame {
    if rel_x == 0 && rel_y == 0 && width == frame.width && height == frame.height {
        return frame;
    }
    if width == 0
        || height == 0
        || rel_x.saturating_add(width) > frame.width
        || rel_y.saturating_add(height) > frame.height
        || !frame.is_valid()
    {
        return frame;
    }
    let fw = frame.width as usize;
    let rx = rel_x as usize;
    let ry = rel_y as usize;
    let cw = width as usize;
    let ch = height as usize;
    let row_bytes = cw * 4;
    let mut out = Vec::with_capacity(ch * row_bytes);
    for y in 0..ch {
        let start = ((ry + y) * fw + rx) * 4;
        out.extend_from_slice(&frame.rgba[start..start + row_bytes]);
    }
    Frame {
        width,
        height,
        rgba: out,
        ..frame
    }
}

/// Virtual desktop bounding box (`SM_XVIRTUALSCREEN`, `SM_YVIRTUALSCREEN`,
/// `SM_CXVIRTUALSCREEN`, `SM_CYVIRTUALSCREEN`). Supports negative origins when a secondary
/// monitor sits left of or above the primary monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtualDesktopBounds {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

/// Normalize a virtual-desktop physical pixel coordinate `(x, y)` into Win32 `SendInput`
/// `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` space (`0..=65535`).
///
/// Returns `None` if the desktop bounds are non-positive or `(x, y)` lies outside the virtual
/// desktop (fail-closed: never clamps out-of-bounds coordinates).
pub fn normalize_virtual_desktop_point(
    x: i32,
    y: i32,
    bounds: VirtualDesktopBounds,
) -> Option<(i32, i32)> {
    if bounds.width <= 0 || bounds.height <= 0 {
        return None;
    }
    let right = i64::from(bounds.left) + i64::from(bounds.width);
    let bottom = i64::from(bounds.top) + i64::from(bounds.height);
    let xi = i64::from(x);
    let yi = i64::from(y);
    if xi < i64::from(bounds.left) || xi >= right || yi < i64::from(bounds.top) || yi >= bottom {
        return None;
    }

    let denom_x = (i64::from(bounds.width) - 1).max(1) as f64;
    let denom_y = (i64::from(bounds.height) - 1).max(1) as f64;
    let nx = (((xi - i64::from(bounds.left)) as f64 * 65535.0) / denom_x).round() as i32;
    let ny = (((yi - i64::from(bounds.top)) as f64 * 65535.0) / denom_y).round() as i32;
    Some((nx.clamp(0, 65535), ny.clamp(0, 65535)))
}

/// Parse optional PC window input mode string (`"foreground"` / `"send_input"` default, or
/// `"background"` / `"post_message"`). Fails closed on unknown values.
pub fn parse_pc_input_mode(raw: Option<&str>) -> Result<PcInputMode, MaaError> {
    let normalized = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    match normalized.as_deref() {
        None | Some("foreground") | Some("send_input") => Ok(PcInputMode::ForegroundOnly),
        Some("background") | Some("post_message") => Ok(PcInputMode::BackgroundSupported),
        Some("auto") | Some("auto_fallback") => Ok(PcInputMode::AutoFallback),
        Some(other) => Err(MaaError::new(
            MaaCode::InvalidParams,
            format!(
                "unsupported pc_window input_mode `{other}` (expected `foreground`, `background`, or `auto`)"
            ),
        )
        .context(json!({
            "reason_code": "invalid_pc_input_mode",
            "input_mode": other,
        }))),
    }
}

/// Pack client-relative `(client_x, client_y)` into a Win32 `WM_MOUSE*` `LPARAM`
/// (`MAKELPARAM(x, y)`), rejecting negative or out-of-16-bit-signed-range coordinates.
pub fn pack_win32_client_lparam(client_x: i32, client_y: i32) -> Option<isize> {
    if client_x < 0
        || client_y < 0
        || client_x > i32::from(i16::MAX)
        || client_y > i32::from(i16::MAX)
    {
        return None;
    }
    let packed = (((client_y as u32) & 0xFFFF) << 16) | ((client_x as u32) & 0xFFFF);
    Some(packed as isize)
}

/// Convert a top-down 32-bit BGRA DIB buffer (`biHeight = -(height as i32)`) into an existing
/// tightly packed RGBA buffer with opaque alpha (`255`), reusing capacity across captures.
pub fn bgra_top_down_into_rgba(
    bgra: &[u8],
    width: u32,
    height: u32,
    rgba: &mut Vec<u8>,
) -> Result<(), MaaError> {
    if width == 0 || height == 0 {
        return Err(MaaError::new(
            MaaCode::DeviceError,
            format!("invalid captured frame dimensions {width}x{height}"),
        ));
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| MaaError::new(MaaCode::DeviceError, "captured frame size overflow"))?;
    if bgra.len() != expected {
        return Err(MaaError::new(
            MaaCode::DeviceError,
            format!(
                "captured BGRA buffer length {} does not match {}x{}x4 ({expected})",
                bgra.len(),
                width,
                height
            ),
        ));
    }
    rgba.resize(expected, 0);
    for i in (0..expected).step_by(4) {
        rgba[i] = bgra[i + 2];
        rgba[i + 1] = bgra[i + 1];
        rgba[i + 2] = bgra[i];
        rgba[i + 3] = 255;
    }
    Ok(())
}

/// Convert a top-down 32-bit BGRA DIB buffer (`biHeight = -(height as i32)`) into tightly packed
/// RGBA with opaque alpha (`255`).
pub fn bgra_top_down_to_rgba(bgra: &[u8], width: u32, height: u32) -> Result<Vec<u8>, MaaError> {
    let mut rgba = Vec::new();
    bgra_top_down_into_rgba(bgra, width, height, &mut rgba)?;
    Ok(rgba)
}

/// Build a bounded linear sequence of `(point, sleep_ms)` waypoints for dragging from `from` to
/// `to` over `duration_ms`. Always terminates at the exact `to` coordinate.
pub fn interpolate_drag_steps(
    from: (i32, i32),
    to: (i32, i32),
    duration_ms: u64,
) -> Vec<((i32, i32), u64)> {
    let steps = ((duration_ms / 16).clamp(2, 32)) as usize;
    let per_step_ms = duration_ms / (steps as u64);
    let mut out = Vec::with_capacity(steps);
    let dx = f64::from(to.0 - from.0);
    let dy = f64::from(to.1 - from.1);
    for idx in 1..=steps {
        let pt = if idx == steps {
            to
        } else {
            let t = (idx as f64) / (steps as f64);
            (
                from.0 + (dx * t).round() as i32,
                from.1 + (dy * t).round() as i32,
            )
        };
        out.push((pt, per_step_ms));
    }
    out
}

/// Map a portable key name (case-insensitive) to a Win32 Virtual-Key (`VK_*`) code.
pub fn map_key_to_vk(key: &str) -> Option<u16> {
    let k = key.trim();
    if k.is_empty() {
        return None;
    }
    if k.len() == 1 {
        let b = k.as_bytes()[0].to_ascii_uppercase();
        if b.is_ascii_uppercase() || b.is_ascii_digit() {
            return Some(u16::from(b));
        }
    }
    match k.to_ascii_lowercase().as_str() {
        "escape" | "esc" => Some(0x1B),
        "enter" | "return" => Some(0x0D),
        "space" => Some(0x20),
        "tab" => Some(0x09),
        "backspace" | "back" => Some(0x08),
        "left" | "arrowleft" => Some(0x25),
        "up" | "arrowup" => Some(0x26),
        "right" | "arrowright" => Some(0x27),
        "down" | "arrowdown" => Some(0x28),
        "f1" => Some(0x70),
        "f2" => Some(0x71),
        "f3" => Some(0x72),
        "f4" => Some(0x73),
        "f5" => Some(0x74),
        "f6" => Some(0x75),
        "f7" => Some(0x76),
        "f8" => Some(0x77),
        "f9" => Some(0x78),
        "f10" => Some(0x79),
        "f11" => Some(0x7A),
        "f12" => Some(0x7B),
        _ => None,
    }
}

/// Result of checking Windows UIPI (User Interface Privilege Isolation) elevation compatibility
/// between the current process (`maa-daemon`) and a target window's owning process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UipiElevationStatus {
    /// Current process can send input to the target window without UIPI privilege blocking.
    Compatible,
    /// Target window belongs to an elevated (Administrator) process while this process is not
    /// elevated; Windows UIPI will silently drop `SendInput` and `PostMessageW` calls.
    TargetElevatedMismatch,
    /// Elevation could not be conclusively determined.
    Unknown,
}

/// Pure decision function mapping process token elevation facts to [`UipiElevationStatus`].
pub fn evaluate_uipi_elevation(
    self_elevated: bool,
    target_elevated: Option<bool>,
    access_denied: bool,
) -> UipiElevationStatus {
    if self_elevated {
        return UipiElevationStatus::Compatible;
    }
    if target_elevated == Some(true) || access_denied {
        return UipiElevationStatus::TargetElevatedMismatch;
    }
    match target_elevated {
        Some(false) => UipiElevationStatus::Compatible,
        None => UipiElevationStatus::Unknown,
        Some(true) => UipiElevationStatus::TargetElevatedMismatch,
    }
}

/// Actionable diagnostic message returned when UIPI elevation mismatch blocks PC input.
pub fn uipi_mismatch_message(mode: crate::pc_window::PcInputMode) -> String {
    let api = match mode {
        crate::pc_window::PcInputMode::ForegroundOnly => "SendInput",
        crate::pc_window::PcInputMode::BackgroundSupported => "PostMessageW",
        crate::pc_window::PcInputMode::AutoFallback => "PostMessageW/SendInput",
    };
    format!(
        "UIPI elevation mismatch: target window is running as Administrator while maa-daemon is not elevated; Windows will silently block {api}. Restart maa-daemon as Administrator or run the game without elevation."
    )
}

/// Adaptive per-window GDI capture strategy with sticky preference.
///
/// Starts at `PrintWindowFirst` (`PW_CLIENTONLY | PW_RENDERFULLCONTENT`, works on occluded/background windows without capturing non-client OS titlebars).
/// When a window consistently returns blank/failed `PrintWindow` frames while `BitBlt` succeeds
/// with non-black pixels, switches to `BitBltFirst` so subsequent frames skip the wasted
/// `PrintWindow` + black-frame scan. Automatically falls back and re-probes on any black frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Win32CaptureStrategy {
    #[default]
    PrintWindowFirst,
    BitBltFirst,
    /// DWM desktop-DC `BitBlt` fallback for DirectX/Vulkan/Unity hardware-accelerated windows
    /// where both `PrintWindow` and window-DC `BitBlt` return black frames.
    DesktopBitBltFirst,
}

impl Win32CaptureStrategy {
    /// Update sticky capture preference based on a two-tier (`PrintWindow` / `BitBlt`) outcome.
    pub fn record_outcome(
        &mut self,
        print_window_ok: bool,
        print_window_black: bool,
        bitblt_ok: bool,
        bitblt_black: bool,
    ) {
        self.record_outcome_with_desktop(
            print_window_ok,
            print_window_black,
            bitblt_ok,
            bitblt_black,
            false,
            true,
        );
    }

    /// Update sticky capture preference across all three tiers (`PrintWindow`, window-DC `BitBlt`,
    /// and DWM desktop-DC `BitBlt`).
    pub fn record_outcome_with_desktop(
        &mut self,
        print_window_ok: bool,
        print_window_black: bool,
        bitblt_ok: bool,
        bitblt_black: bool,
        desktop_ok: bool,
        desktop_black: bool,
    ) {
        let pw_clean = print_window_ok && !print_window_black;
        let blt_clean = bitblt_ok && !bitblt_black;
        let desk_clean = desktop_ok && !desktop_black;
        match *self {
            Self::PrintWindowFirst => {
                if !pw_clean {
                    if blt_clean {
                        *self = Self::BitBltFirst;
                    } else if desk_clean {
                        *self = Self::DesktopBitBltFirst;
                    }
                }
            }
            Self::BitBltFirst => {
                if !blt_clean {
                    if pw_clean {
                        *self = Self::PrintWindowFirst;
                    } else if desk_clean {
                        *self = Self::DesktopBitBltFirst;
                    }
                }
            }
            Self::DesktopBitBltFirst => {
                if !desk_clean {
                    if pw_clean {
                        *self = Self::PrintWindowFirst;
                    } else if blt_clean {
                        *self = Self::BitBltFirst;
                    }
                }
            }
        }
    }
}

/// Returns `true` when a Win32 `HGDIOBJ` return value is either null (`0`) or `HGDI_ERROR`
/// (`usize::MAX`, i.e. `(HGDIOBJ)(LONG_PTR)-1`).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn is_invalid_gdi_handle_addr(addr: usize) -> bool {
    addr == 0 || addr == usize::MAX
}

/// Update cached `(window_id, hwnd)` and reset sticky capture strategy whenever the resolved
/// target `HWND` changes (including explicit `hwnd:0x...` selectors).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn update_cached_hwnd_and_strategy(
    cache: &mut Option<(String, usize)>,
    strategy: &mut Win32CaptureStrategy,
    window_id: &str,
    resolved_hwnd: usize,
) -> bool {
    let changed = match cache.as_ref() {
        Some((_, prev_hwnd)) => *prev_hwnd != resolved_hwnd,
        None => true,
    };
    *cache = Some((window_id.to_string(), resolved_hwnd));
    if changed {
        *strategy = Win32CaptureStrategy::PrintWindowFirst;
    }
    changed
}

/// Update sticky capture strategy after a capture attempt, skipping the mutation when
/// `PrintWindow` was skipped because the window preflight found it unresponsive. Transient
/// hung-window states must not downgrade the sticky strategy away from `PrintWindowFirst`.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn apply_capture_strategy_outcome(
    strategy: &mut Win32CaptureStrategy,
    pw_skipped_unresponsive: bool,
    outcome: (bool, bool, bool, bool, bool, bool),
) {
    if pw_skipped_unresponsive {
        return;
    }
    let (print_window_ok, print_window_black, bitblt_ok, bitblt_black, desktop_ok, desktop_black) =
        outcome;
    strategy.record_outcome_with_desktop(
        print_window_ok,
        print_window_black,
        bitblt_ok,
        bitblt_black,
        desktop_ok,
        desktop_black,
    );
}

/// Combine move/absolute/virtual-desktop flags with `MOUSEEVENTF_LEFTUP` so Win32 `SendInput`
/// honors the endpoint `(dx, dy)` instead of silently ignoring coordinates on a bare `LEFTUP`.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn combine_absolute_mouse_up_flags(move_flags: u32, left_up_flag: u32) -> u32 {
    move_flags | left_up_flag
}

/// Execute drag move steps sequentially, aborting on the first move error while always invoking
/// `release` so the mouse button is never left stuck down.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn run_drag_steps_with_release<T, FMove, FRelease>(
    steps: impl IntoIterator<Item = T>,
    mut send_move: FMove,
    mut release: FRelease,
) -> Result<(), String>
where
    FMove: FnMut(T) -> Result<(), String>,
    FRelease: FnMut() -> Result<(), String>,
{
    for step in steps {
        if let Err(move_err) = send_move(step) {
            let _ = release();
            return Err(move_err);
        }
    }
    release()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_selector_matches_title_rejects_recycled_hwnd_with_different_title() {
        let sel = Win32WindowSelector::parse("Arknights").unwrap();
        assert!(sel.matches_title("Arknights - MuMu Player 12"));
        assert!(sel.matches_title("arknights"));
        assert!(!sel.matches_title("Notepad"));
        assert!(!sel.matches_title(""));

        let hwnd_sel = Win32WindowSelector::parse("hwnd:0x1234").unwrap();
        assert!(hwnd_sel.matches_title("Any Title"));
    }

    #[test]
    fn sticky_capture_strategy_switches_on_black_fallback_and_recovers() {
        let mut s = Win32CaptureStrategy::default();
        assert_eq!(s, Win32CaptureStrategy::PrintWindowFirst);

        // PrintWindow succeeds non-black -> stay PrintWindowFirst
        s.record_outcome(true, false, false, true);
        assert_eq!(s, Win32CaptureStrategy::PrintWindowFirst);

        // PrintWindow returns black, BitBlt succeeds non-black -> stick to BitBltFirst
        s.record_outcome(true, true, true, false);
        assert_eq!(s, Win32CaptureStrategy::BitBltFirst);

        // BitBlt continues clean -> stay BitBltFirst
        s.record_outcome(false, true, true, false);
        assert_eq!(s, Win32CaptureStrategy::BitBltFirst);

        // BitBlt returns black (e.g. window occluded), PrintWindow succeeds clean -> recover to PrintWindowFirst
        s.record_outcome(true, false, true, true);
        assert_eq!(s, Win32CaptureStrategy::PrintWindowFirst);
        // Both PrintWindow and window BitBlt black, desktop DC clean -> stick to DesktopBitBltFirst
        s.record_outcome_with_desktop(true, true, true, true, true, false);
        assert_eq!(s, Win32CaptureStrategy::DesktopBitBltFirst);
        // Desktop DC stays clean -> stay DesktopBitBltFirst
        s.record_outcome_with_desktop(false, true, false, true, true, false);
        assert_eq!(s, Win32CaptureStrategy::DesktopBitBltFirst);
        // Desktop DC fails/black, PrintWindow recovers clean -> back to PrintWindowFirst
        s.record_outcome_with_desktop(true, false, false, true, false, true);
        assert_eq!(s, Win32CaptureStrategy::PrintWindowFirst);
    }

    #[test]
    fn unresponsive_printwindow_skip_preserves_sticky_capture_strategy() {
        let mut strategy = Win32CaptureStrategy::PrintWindowFirst;
        // This outcome would normally downgrade PrintWindowFirst to BitBltFirst.
        apply_capture_strategy_outcome(
            &mut strategy,
            true,
            (false, true, true, false, false, true),
        );
        assert_eq!(strategy, Win32CaptureStrategy::PrintWindowFirst);

        let mut strategy = Win32CaptureStrategy::BitBltFirst;
        // This outcome would normally switch BitBltFirst to DesktopBitBltFirst.
        apply_capture_strategy_outcome(&mut strategy, true, (true, true, false, true, true, false));
        assert_eq!(strategy, Win32CaptureStrategy::BitBltFirst);

        // When PrintWindow actually ran, the same outcome updates the sticky strategy normally.
        apply_capture_strategy_outcome(
            &mut strategy,
            false,
            (true, true, false, true, true, false),
        );
        assert_eq!(strategy, Win32CaptureStrategy::DesktopBitBltFirst);
    }

    #[test]
    fn ensure_windows_dpi_awareness_is_idempotent() {
        let first = ensure_windows_dpi_awareness();
        let second = ensure_windows_dpi_awareness();
        assert_eq!(first, second);
    }

    #[test]
    fn selector_parses_hwnd_hex_decimal_and_title() {
        assert_eq!(
            Win32WindowSelector::parse("hwnd:0x1A04").unwrap(),
            Win32WindowSelector::Hwnd(0x1A04)
        );
        assert_eq!(
            Win32WindowSelector::parse("HWND:4096").unwrap(),
            Win32WindowSelector::Hwnd(4096)
        );
        assert_eq!(
            Win32WindowSelector::parse("title:Arknights").unwrap(),
            Win32WindowSelector::Title("Arknights".to_string())
        );
        assert_eq!(
            Win32WindowSelector::parse("明日方舟").unwrap(),
            Win32WindowSelector::Title("明日方舟".to_string())
        );
        assert!(Win32WindowSelector::parse("").is_err());
        assert!(Win32WindowSelector::parse("hwnd:0").is_err());
        assert!(Win32WindowSelector::parse("hwnd:nothex").is_err());
    }

    #[test]
    fn select_window_prefers_exact_title_and_ignores_hidden_or_zero_size() {
        let candidates = vec![
            Win32WindowCandidate {
                hwnd: 1,
                title: "Arknights".into(),
                visible: false,
                client_width: 1920,
                client_height: 1080,
            },
            Win32WindowCandidate {
                hwnd: 2,
                title: "Arknights Launcher".into(),
                visible: true,
                client_width: 1280,
                client_height: 720,
            },
            Win32WindowCandidate {
                hwnd: 3,
                title: "Arknights".into(),
                visible: true,
                client_width: 1920,
                client_height: 1080,
            },
        ];
        let exact =
            select_window(&candidates, &Win32WindowSelector::Title("arknights".into())).unwrap();
        assert_eq!(exact.hwnd, 3);

        let sub =
            select_window(&candidates, &Win32WindowSelector::Title("launcher".into())).unwrap();
        assert_eq!(sub.hwnd, 2);

        let by_hwnd = select_window(&candidates, &Win32WindowSelector::Hwnd(1)).unwrap();
        assert_eq!(by_hwnd.hwnd, 1);
    }

    #[test]
    fn virtual_desktop_normalization_handles_negative_multi_monitor_and_rejects_oob() {
        let bounds = VirtualDesktopBounds {
            left: -1920,
            top: 0,
            width: 3840,
            height: 1080,
        };
        assert_eq!(
            normalize_virtual_desktop_point(-1920, 0, bounds),
            Some((0, 0))
        );
        assert_eq!(
            normalize_virtual_desktop_point(1919, 1079, bounds),
            Some((65535, 65535))
        );
        let mid = normalize_virtual_desktop_point(0, 540, bounds).unwrap();
        assert!((mid.0 - 32768).abs() <= 20);
        assert!((mid.1 - 32768).abs() <= 40);

        // Out-of-bounds rejected fail-closed
        assert_eq!(normalize_virtual_desktop_point(-1921, 0, bounds), None);
        assert_eq!(normalize_virtual_desktop_point(1920, 0, bounds), None);
        assert_eq!(normalize_virtual_desktop_point(0, 1080, bounds), None);
    }

    #[test]
    fn bgra_top_down_conversion_swaps_channels_and_sets_opaque_alpha() {
        let bgra = vec![10, 20, 30, 0, 40, 50, 60, 128];
        let rgba = bgra_top_down_to_rgba(&bgra, 2, 1).unwrap();
        assert_eq!(rgba, vec![30, 20, 10, 255, 60, 50, 40, 255]);
        assert!(bgra_top_down_to_rgba(&bgra, 3, 1).is_err());
        assert!(bgra_top_down_to_rgba(&[], 0, 1).is_err());
    }

    #[test]
    fn drag_interpolation_and_vk_mapping_work() {
        let steps = interpolate_drag_steps((100, 200), (500, 200), 160);
        assert_eq!(steps.len(), 10);
        assert_eq!(steps.last().unwrap().0, (500, 200));

        assert_eq!(map_key_to_vk("Escape"), Some(0x1B));
        assert_eq!(map_key_to_vk("space"), Some(0x20));
        assert_eq!(map_key_to_vk("a"), Some(0x41));
        assert_eq!(map_key_to_vk("F12"), Some(0x7B));
        assert_eq!(map_key_to_vk("unknown_key"), None);
    }

    #[test]
    fn input_mode_parsing_and_client_lparam_packing_fail_closed() {
        assert_eq!(
            parse_pc_input_mode(None).unwrap(),
            PcInputMode::ForegroundOnly
        );
        assert_eq!(
            parse_pc_input_mode(Some("")).unwrap(),
            PcInputMode::ForegroundOnly
        );
        assert_eq!(
            parse_pc_input_mode(Some("foreground")).unwrap(),
            PcInputMode::ForegroundOnly
        );
        assert_eq!(
            parse_pc_input_mode(Some("send_input")).unwrap(),
            PcInputMode::ForegroundOnly
        );
        assert_eq!(
            parse_pc_input_mode(Some("background")).unwrap(),
            PcInputMode::BackgroundSupported
        );
        assert_eq!(
            parse_pc_input_mode(Some("post_message")).unwrap(),
            PcInputMode::BackgroundSupported
        );
        assert_eq!(
            parse_pc_input_mode(Some("auto")).unwrap(),
            PcInputMode::AutoFallback
        );
        assert_eq!(
            parse_pc_input_mode(Some("AUTO_FALLBACK")).unwrap(),
            PcInputMode::AutoFallback
        );
        assert_eq!(
            parse_pc_input_mode(Some("invalid_mode")).unwrap_err().code,
            MaaCode::InvalidParams
        );

        assert_eq!(pack_win32_client_lparam(0, 0), Some(0));
        assert_eq!(
            pack_win32_client_lparam(640, 360),
            Some(((360u32 << 16) | 640u32) as isize)
        );
        assert_eq!(pack_win32_client_lparam(-1, 100), None);
        assert_eq!(pack_win32_client_lparam(100, -5), None);
        assert_eq!(pack_win32_client_lparam(40_000, 100), None);
    }

    #[test]
    fn bgra_top_down_into_rgba_reuses_buffer_across_sizes() {
        let mut buf = Vec::new();
        let bgra_1 = [10u8, 20, 30, 0, 40, 50, 60, 0];
        bgra_top_down_into_rgba(&bgra_1, 2, 1, &mut buf).unwrap();
        assert_eq!(buf, vec![30, 20, 10, 255, 60, 50, 40, 255]);

        let bgra_2 = [1u8, 2, 3, 0];
        bgra_top_down_into_rgba(&bgra_2, 1, 1, &mut buf).unwrap();
        assert_eq!(buf, vec![3, 2, 1, 255]);
        assert!(buf.capacity() >= 8);
    }

    #[test]
    fn select_embedded_render_child_picks_16_9_canvas_under_mumu_titlebar() {
        let children = vec![
            Win32ChildCandidate {
                hwnd: 0x101,
                rel_x: 0,
                rel_y: 0,
                width: 1280,
                height: 40,
                visible: true,
            },
            Win32ChildCandidate {
                hwnd: 0x202,
                rel_x: 0,
                rel_y: 40,
                width: 1280,
                height: 720,
                visible: true,
            },
        ];
        let picked = select_embedded_render_child(1280, 760, &children).expect("render child");
        assert_eq!(picked.hwnd, 0x202);
        assert_eq!(
            (picked.rel_x, picked.rel_y, picked.width, picked.height),
            (0, 40, 1280, 720)
        );

        // Exact 16:9 parent never swaps to a child.
        assert!(select_embedded_render_child(1280, 720, &children).is_none());
    }

    #[test]
    fn crop_rgba_subrect_extracts_exact_render_canvas() {
        let mut rgba = vec![0u8; 4 * 6 * 4];
        for y in 2..6 {
            for x in 0..4 {
                let idx = (y * 4 + x) * 4;
                rgba[idx] = 99;
                rgba[idx + 3] = 255;
            }
        }
        let f = Frame::new("f1", 4, 6, rgba);
        let cropped = crop_rgba_subrect(f, 0, 2, 4, 4);
        assert_eq!((cropped.width, cropped.height), (4, 4));
        assert_eq!(cropped.rgba.len(), 4 * 4 * 4);
        assert!(cropped
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| px[0] == 99 && px[3] == 255));
    }

    #[test]
    fn uipi_elevation_evaluation_detects_mismatch_and_allows_compatible() {
        assert_eq!(
            evaluate_uipi_elevation(true, Some(true), false),
            UipiElevationStatus::Compatible
        );
        assert_eq!(
            evaluate_uipi_elevation(true, None, true),
            UipiElevationStatus::Compatible
        );
        assert_eq!(
            evaluate_uipi_elevation(false, Some(false), false),
            UipiElevationStatus::Compatible
        );
        assert_eq!(
            evaluate_uipi_elevation(false, Some(true), false),
            UipiElevationStatus::TargetElevatedMismatch
        );
        assert_eq!(
            evaluate_uipi_elevation(false, None, true),
            UipiElevationStatus::TargetElevatedMismatch
        );
        assert_eq!(
            evaluate_uipi_elevation(false, None, false),
            UipiElevationStatus::Unknown
        );
        let msg = uipi_mismatch_message(crate::pc_window::PcInputMode::BackgroundSupported);
        assert!(msg.contains("PostMessageW"));
        assert!(msg.contains("Administrator"));
    }

    #[test]
    fn f_p2_031_crop_rgba_subrect_preserves_timestamp_and_session_metadata() {
        let mut f = Frame::new("f-meta", 4, 6, vec![77u8; 4 * 6 * 4])
            .with_timestamp("2026-12-26T12:00:00Z")
            .with_frame_index(42)
            .with_dpi_scale(1.5)
            .with_health_flags(vec!["hdr".to_string()]);
        f.timebase = maa_types::frame::FrameTimebase::WallClock;
        f.media_pts_ns = Some(9_876_543_210);

        let cropped = crop_rgba_subrect(f, 0, 2, 4, 4);
        assert_eq!((cropped.width, cropped.height), (4, 4));
        assert_eq!(cropped.id, "f-meta");
        assert_eq!(cropped.captured_at, "2026-12-26T12:00:00Z");
        assert_eq!(cropped.frame_index, Some(42));
        assert_eq!(cropped.dpi_scale, Some(1.5));
        assert_eq!(cropped.health_flags, vec!["hdr".to_string()]);
        assert_eq!(cropped.timebase, maa_types::frame::FrameTimebase::WallClock);
        assert_eq!(cropped.media_pts_ns, Some(9_876_543_210));
    }

    #[test]
    fn f_p2_032_gdi_handle_validator_rejects_null_and_hgdi_error() {
        assert!(is_invalid_gdi_handle_addr(0));
        assert!(is_invalid_gdi_handle_addr((-1_isize) as usize));
        assert!(is_invalid_gdi_handle_addr(usize::MAX));
        assert!(!is_invalid_gdi_handle_addr(0x1234));
    }

    #[test]
    fn f_p2_033_hwnd_selector_updates_cache_and_resets_sticky_capture_strategy() {
        let mut cache: Option<(String, usize)> = None;
        let mut strategy = Win32CaptureStrategy::DesktopBitBltFirst;

        // First hwnd populates cache and resets strategy to PrintWindowFirst.
        assert!(update_cached_hwnd_and_strategy(
            &mut cache,
            &mut strategy,
            "hwnd:0x100",
            0x100
        ));
        assert_eq!(cache, Some(("hwnd:0x100".to_string(), 0x100)));
        assert_eq!(strategy, Win32CaptureStrategy::PrintWindowFirst);

        // Same hwnd keeps learned sticky strategy.
        strategy = Win32CaptureStrategy::BitBltFirst;
        assert!(!update_cached_hwnd_and_strategy(
            &mut cache,
            &mut strategy,
            "hwnd:0x100",
            0x100
        ));
        assert_eq!(strategy, Win32CaptureStrategy::BitBltFirst);

        // Switching to another explicit hwnd resets sticky strategy to PrintWindowFirst.
        assert!(update_cached_hwnd_and_strategy(
            &mut cache,
            &mut strategy,
            "hwnd:0x200",
            0x200
        ));
        assert_eq!(cache, Some(("hwnd:0x200".to_string(), 0x200)));
        assert_eq!(strategy, Win32CaptureStrategy::PrintWindowFirst);
    }

    #[test]
    fn f_p2_034_drag_propagates_move_error_releases_button_and_combines_leftup_flags() {
        // Mid-drag error stops further moves, still triggers button release, and returns Err.
        let mut moves = Vec::new();
        let mut released = false;
        let err = run_drag_steps_with_release(
            [1, 2, 3],
            |step| {
                moves.push(step);
                if step == 2 {
                    Err("mid-drag move failed".to_string())
                } else {
                    Ok(())
                }
            },
            || {
                released = true;
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(err, "mid-drag move failed");
        assert_eq!(moves, vec![1, 2]);
        assert!(
            released,
            "mouse button must still be released on mid-drag error"
        );

        // Foreground LEFTUP must retain MOVE|ABSOLUTE|VIRTUALDESK bits so Win32 honors (tx, ty).
        let move_flags = 0x0001 | 0x8000 | 0x4000;
        let left_up = 0x0004;
        let combined = combine_absolute_mouse_up_flags(move_flags, left_up);
        assert_eq!(combined, move_flags | left_up);
        assert_ne!(combined & move_flags, 0);
        assert_ne!(combined & left_up, 0);
    }
}

#[cfg(target_os = "windows")]
mod win32_impl {
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;

    use super::apply_capture_strategy_outcome;

    use maa_types::error::{MaaCode, MaaError};
    use maa_types::frame::Frame;
    use serde_json::json;
    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, HANDLE, HWND, LPARAM, POINT, RECT, WPARAM,
    };
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, ClientToScreen, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject,
        GetDC, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
        HBITMAP, HDC, HGDIOBJ, SRCCOPY,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows_sys::Win32::Storage::Xps::PrintWindow;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
        MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE,
        MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumChildWindows, EnumWindows, GetClientRect, GetForegroundWindow, GetSystemMetrics,
        GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsHungAppWindow, IsIconic,
        IsWindow, IsWindowVisible, PostMessageW, SendMessageTimeoutW, SMTO_ABORTIFHUNG, SMTO_BLOCK,
        SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WM_KEYDOWN,
        WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NULL,
    };

    use super::{
        bgra_top_down_to_rgba, crop_rgba_subrect, evaluate_uipi_elevation, interpolate_drag_steps,
        map_key_to_vk, normalize_virtual_desktop_point, pack_win32_client_lparam,
        select_embedded_render_child, select_window, uipi_mismatch_message, UipiElevationStatus,
        VirtualDesktopBounds, Win32CaptureStrategy, Win32ChildCandidate, Win32WindowCandidate,
        Win32WindowSelector,
    };

    const MK_LBUTTON_WPARAM: WPARAM = 0x0001;
    const WM_KEYUP_LPARAM: LPARAM = 0xC000_0001u32 as isize;
    use crate::pc_window::{
        is_frame_all_black, MappedPcPoint, PcClientRect, PcInputMode, PcWindowBackend,
        PcWindowMetrics,
    };
    use crate::surface::{
        InputDispatchResult, SurfaceTarget, WindowFocus, WindowState, WindowVisibility,
    };

    /// `PW_CLIENTONLY` (Win32 `WinUser.h`): copy only the client area (excludes OS titlebar & borders).
    const PW_CLIENTONLY: u32 = 0x0000_0001;
    /// `PW_RENDERFULLCONTENT` (Windows 8.1+): asks DWM to render hardware-accelerated content.
    const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;
    /// Combined flags for client-sized DIB capture so non-client OS chrome never shifts or clips frames.
    const PW_CLIENT_FULL_CONTENT: u32 = PW_CLIENTONLY | PW_RENDERFULLCONTENT;
    /// Maximum time spent probing a target window's message loop before skipping `PrintWindow`.
    const PRINT_WINDOW_PREFLIGHT_TIMEOUT_MS: u32 = 300;

    struct WindowDcGuard {
        hwnd: HWND,
        hdc: HDC,
    }
    impl Drop for WindowDcGuard {
        fn drop(&mut self) {
            if !self.hdc.is_null() {
                unsafe {
                    ReleaseDC(self.hwnd, self.hdc);
                }
            }
        }
    }

    /// Reusable top-down 32-bit DIB capture surface cached by `(width, height)` inside
    /// `Win32WindowBackend` to avoid per-frame GDI DC/bitmap allocation churn.
    struct CachedDibBuffer {
        mem_dc: HDC,
        bmp: HBITMAP,
        old_bmp: HGDIOBJ,
        bits: *mut c_void,
        width: u32,
        height: u32,
        byte_len: usize,
    }

    // SAFETY: `CachedDibBuffer` is exclusively owned behind a `Mutex` inside `Win32WindowBackend`,
    // never shared concurrently across threads, and its GDI handles are freed on `Drop`.
    unsafe impl Send for CachedDibBuffer {}

    impl CachedDibBuffer {
        fn new(window_dc: HDC, width: u32, height: u32) -> Result<Self, MaaError> {
            let byte_len = (width as usize)
                .checked_mul(height as usize)
                .and_then(|px| px.checked_mul(4))
                .ok_or_else(|| MaaError::new(MaaCode::DeviceError, "capture buffer overflow"))?;

            let mem_dc = unsafe { CreateCompatibleDC(window_dc) };
            if mem_dc.is_null() {
                return Err(MaaError::new(
                    MaaCode::DeviceError,
                    "Win32 CreateCompatibleDC returned null",
                ));
            }
            // Wrap `mem_dc` in RAII `Self` immediately so any subsequent error path automatically
            // releases `bmp` (if created) and `mem_dc` via `Drop`.
            let mut dib = Self {
                mem_dc,
                bmp: null_mut(),
                old_bmp: null_mut(),
                bits: null_mut(),
                width,
                height,
                byte_len,
            };

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32), // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [Default::default()],
            };

            let mut bits: *mut c_void = null_mut();
            let bmp = unsafe {
                CreateDIBSection(dib.mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0)
            };
            dib.bmp = bmp;
            if dib.bmp.is_null() || bits.is_null() {
                return Err(MaaError::new(
                    MaaCode::DeviceError,
                    "Win32 CreateDIBSection failed",
                ));
            }
            dib.bits = bits;

            let old_bmp = unsafe { SelectObject(dib.mem_dc, dib.bmp as HGDIOBJ) };
            if super::is_invalid_gdi_handle_addr(old_bmp as usize) {
                return Err(MaaError::new(
                    MaaCode::DeviceError,
                    "Win32 SelectObject failed for DIB bitmap",
                ));
            }
            dib.old_bmp = old_bmp;
            Ok(dib)
        }

        fn as_slice(&self) -> &[u8] {
            unsafe { std::slice::from_raw_parts(self.bits as *const u8, self.byte_len) }
        }
    }

    impl Drop for CachedDibBuffer {
        fn drop(&mut self) {
            unsafe {
                if !super::is_invalid_gdi_handle_addr(self.old_bmp as usize)
                    && !self.mem_dc.is_null()
                {
                    SelectObject(self.mem_dc, self.old_bmp);
                }
                if !self.bmp.is_null() {
                    DeleteObject(self.bmp as HGDIOBJ);
                }
                if !self.mem_dc.is_null() {
                    DeleteDC(self.mem_dc);
                }
            }
        }
    }

    struct OwnedHandle(HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    fn query_process_elevation(process: HANDLE) -> Result<bool, u32> {
        let mut token: HANDLE = null_mut();
        let ok = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) };
        if ok == 0 || token.is_null() {
            return Err(unsafe { GetLastError() });
        }
        let _token_guard = OwnedHandle(token);
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut returned: u32 = 0;
        let info_ok = unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                (&mut elevation as *mut TOKEN_ELEVATION).cast::<c_void>(),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut returned,
            )
        };
        if info_ok == 0 {
            return Err(unsafe { GetLastError() });
        }
        Ok(elevation.TokenIsElevated != 0)
    }

    fn check_hwnd_uipi_status(hwnd: HWND) -> UipiElevationStatus {
        let self_elevated = match query_process_elevation(unsafe { GetCurrentProcess() }) {
            Ok(v) => v,
            Err(_) => return UipiElevationStatus::Unknown,
        };
        if self_elevated {
            return UipiElevationStatus::Compatible;
        }
        let mut target_pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut target_pid);
        }
        if target_pid == 0 {
            return UipiElevationStatus::Unknown;
        }
        if target_pid == unsafe { GetCurrentProcessId() } {
            return UipiElevationStatus::Compatible;
        }
        let target_proc = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, target_pid) };
        if target_proc.is_null() {
            let err = unsafe { GetLastError() };
            return evaluate_uipi_elevation(false, None, err == ERROR_ACCESS_DENIED);
        }
        let _proc_guard = OwnedHandle(target_proc);
        match query_process_elevation(target_proc) {
            Ok(elev) => evaluate_uipi_elevation(false, Some(elev), false),
            Err(err) => evaluate_uipi_elevation(false, None, err == ERROR_ACCESS_DENIED),
        }
    }

    fn ensure_uipi_compatible(hwnd: HWND, mode: PcInputMode) -> Result<(), InputDispatchResult> {
        if check_hwnd_uipi_status(hwnd) == UipiElevationStatus::TargetElevatedMismatch {
            return Err(InputDispatchResult::permission_denied(
                uipi_mismatch_message(mode),
            ));
        }
        Ok(())
    }

    fn post_msg(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Result<(), String> {
        let ok = unsafe { PostMessageW(hwnd, msg, wparam, lparam) };
        if ok == 0 {
            Err(format!(
                "Win32 PostMessageW(0x{msg:x}) failed (possibly blocked by UIPI/UAC or invalid window)"
            ))
        } else {
            Ok(())
        }
    }

    fn read_window_title(hwnd: HWND) -> String {
        unsafe {
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len as usize) + 1];
            let copied = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if copied <= 0 {
                return String::new();
            }
            String::from_utf16_lossy(&buf[..copied as usize])
        }
    }

    /// Read a title on capture/metrics hot paths without risking a synchronous `GetWindowTextW`
    /// (`WM_GETTEXT`) block when the target window is currently hung.
    fn read_window_title_if_responsive(hwnd: HWND) -> Option<String> {
        if unsafe { IsHungAppWindow(hwnd) } != 0 {
            None
        } else {
            Some(read_window_title(hwnd))
        }
    }

    /// Fast preflight before `PrintWindow`: reject hung windows immediately, then bound the
    /// message-loop responsiveness probe with `SendMessageTimeoutW` to avoid wedging the daemon.
    fn is_window_responsive(hwnd: HWND, timeout_ms: u32) -> bool {
        if unsafe { IsHungAppWindow(hwnd) } != 0 {
            return false;
        }
        let mut result: usize = 0;
        unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_NULL,
                0,
                0,
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                timeout_ms,
                &mut result,
            ) != 0
        }
    }

    fn read_client_size(hwnd: HWND) -> (u32, u32) {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let ok = unsafe { GetClientRect(hwnd, &mut rect) };
        if ok == 0 {
            return (0, 0);
        }
        let w = (rect.right - rect.left).max(0) as u32;
        let h = (rect.bottom - rect.top).max(0) as u32;
        (w, h)
    }

    unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let out = &mut *(lparam as *mut Vec<Win32WindowCandidate>);
        let visible = IsWindowVisible(hwnd) != 0;
        let title = read_window_title(hwnd);
        if title.is_empty() {
            return 1;
        }
        let (client_width, client_height) = read_client_size(hwnd);
        out.push(Win32WindowCandidate {
            hwnd: hwnd as usize,
            title,
            visible,
            client_width,
            client_height,
        });
        1
    }

    fn enumerate_candidates() -> Result<Vec<Win32WindowCandidate>, MaaError> {
        let mut list: Vec<Win32WindowCandidate> = Vec::new();
        let ok = unsafe { EnumWindows(Some(enum_windows_cb), (&mut list as *mut _) as LPARAM) };
        if ok == 0 && list.is_empty() {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "Win32 EnumWindows failed",
            ));
        }
        Ok(list)
    }

    struct ChildEnumCtx {
        parent_origin: POINT,
        list: Vec<Win32ChildCandidate>,
    }

    unsafe extern "system" fn enum_child_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam as *mut ChildEnumCtx) };
        let visible = unsafe { IsWindowVisible(hwnd) } != 0;
        if !visible {
            return 1;
        }
        let (width, height) = read_client_size(hwnd);
        if width < 320 || height < 180 {
            return 1;
        }
        let mut origin = POINT { x: 0, y: 0 };
        if unsafe { ClientToScreen(hwnd, &mut origin) } == 0 {
            return 1;
        }
        ctx.list.push(Win32ChildCandidate {
            hwnd: hwnd as usize,
            rel_x: origin.x - ctx.parent_origin.x,
            rel_y: origin.y - ctx.parent_origin.y,
            width,
            height,
            visible,
        });
        1
    }

    fn find_embedded_render_child(
        top_hwnd: HWND,
        parent_origin: POINT,
        parent_w: u32,
        parent_h: u32,
    ) -> Option<Win32ChildCandidate> {
        if u64::from(parent_w) * 9 == u64::from(parent_h) * 16 {
            return None;
        }
        let mut ctx = ChildEnumCtx {
            parent_origin,
            list: Vec::new(),
        };
        unsafe {
            EnumChildWindows(
                top_hwnd,
                Some(enum_child_windows_cb),
                (&mut ctx as *mut _) as LPARAM,
            );
        }
        select_embedded_render_child(parent_w, parent_h, &ctx.list).cloned()
    }

    fn resolve_background_target_hwnd(top_hwnd: HWND) -> HWND {
        let (pw, ph) = read_client_size(top_hwnd);
        let mut origin = POINT { x: 0, y: 0 };
        if unsafe { ClientToScreen(top_hwnd, &mut origin) } != 0 {
            if let Some(child) = find_embedded_render_child(top_hwnd, origin, pw, ph) {
                return child.hwnd as HWND;
            }
        }
        top_hwnd
    }

    fn resolve_hwnd(window_id: &str) -> Result<HWND, MaaError> {
        let selector = Win32WindowSelector::parse(window_id)?;
        match selector {
            Win32WindowSelector::Hwnd(raw) => {
                let hwnd = raw as HWND;
                let valid = unsafe { IsWindow(hwnd) } != 0;
                if !valid {
                    return Err(MaaError::new(
                        MaaCode::NotFound,
                        format!("pc window hwnd:0x{raw:x} is no longer valid"),
                    )
                    .context(json!({ "reason_code": "window_not_found" })));
                }
                Ok(hwnd)
            }
            Win32WindowSelector::Title(_) => {
                let candidates = enumerate_candidates()?;
                let matched = select_window(&candidates, &selector)?;
                Ok(matched.hwnd as HWND)
            }
        }
    }

    fn virtual_desktop_bounds() -> VirtualDesktopBounds {
        unsafe {
            VirtualDesktopBounds {
                left: GetSystemMetrics(SM_XVIRTUALSCREEN),
                top: GetSystemMetrics(SM_YVIRTUALSCREEN),
                width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
                height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
            }
        }
    }

    fn mouse_input(dx: i32, dy: i32, flags: u32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn send_inputs(inputs: &[INPUT]) -> Result<(), String> {
        let expected = inputs.len() as u32;
        let sent = unsafe {
            SendInput(
                expected,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            )
        };
        if sent != expected {
            return Err(format!(
                "Win32 SendInput dispatched {sent}/{expected} events (possibly blocked by UIPI/UAC)"
            ));
        }
        Ok(())
    }

    /// Live Windows desktop backend implementing [`PcWindowBackend`] via GDI (`PrintWindow` with
    /// `BitBlt` fallback + reusable DIB buffer cache) and either foreground `SendInput` (default)
    /// or background `PostMessageW`.
    pub struct Win32WindowBackend {
        frame_seq: AtomicU64,
        input_mode: PcInputMode,
        foreground_fallback: AtomicBool,
        dib_cache: Mutex<Option<CachedDibBuffer>>,
        /// Cached `(window_id, hwnd)` for O(1) lookup without per-frame `EnumWindows`, with
        /// automatic self-healing re-resolution when `IsWindow(hwnd) == 0`.
        hwnd_cache: Mutex<Option<(String, usize)>>,
        /// Sticky per-window capture strategy (`PrintWindowFirst` vs `BitBltFirst`).
        capture_strategy: Mutex<Win32CaptureStrategy>,
    }

    impl std::fmt::Debug for Win32WindowBackend {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Win32WindowBackend")
                .field("frame_seq", &self.frame_seq.load(Ordering::Relaxed))
                .field("input_mode", &self.input_mode)
                .field(
                    "foreground_fallback",
                    &self.foreground_fallback.load(Ordering::Relaxed),
                )
                .finish()
        }
    }

    impl Default for Win32WindowBackend {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Win32WindowBackend {
        pub fn new() -> Self {
            Self::with_input_mode(PcInputMode::ForegroundOnly)
        }

        pub fn with_input_mode(input_mode: PcInputMode) -> Self {
            super::ensure_windows_dpi_awareness();
            Self {
                frame_seq: AtomicU64::new(0),
                input_mode,
                foreground_fallback: AtomicBool::new(false),
                dib_cache: Mutex::new(None),
                hwnd_cache: Mutex::new(None),
                capture_strategy: Mutex::new(Win32CaptureStrategy::PrintWindowFirst),
            }
        }

        /// Resolve `window_id` to a live `HWND` using the cached handle when still valid,
        /// automatically self-healing by re-enumerating title-selected windows if the previous
        /// handle became invalid (for example after game restart or launcher-to-client handoff).
        fn resolve_hwnd_cached(&self, window_id: &str) -> Result<HWND, MaaError> {
            let selector = Win32WindowSelector::parse(window_id)?;
            if let Win32WindowSelector::Hwnd(_) = selector {
                let hwnd = resolve_hwnd(window_id)?;
                let mut cache = self.hwnd_cache.lock().unwrap_or_else(|e| e.into_inner());
                let mut strat = self
                    .capture_strategy
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                super::update_cached_hwnd_and_strategy(
                    &mut cache,
                    &mut strat,
                    window_id,
                    hwnd as usize,
                );
                return Ok(hwnd);
            }
            {
                let guard = self.hwnd_cache.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((cached_id, cached_raw)) = guard.as_ref() {
                    if cached_id == window_id {
                        let hwnd = *cached_raw as HWND;
                        let valid = unsafe { IsWindow(hwnd) } != 0;
                        let visible = valid && unsafe { IsWindowVisible(hwnd) } != 0;
                        if visible {
                            let title_matches = match read_window_title_if_responsive(hwnd) {
                                Some(title) => selector.matches_title(&title),
                                // Hung but valid/visible cached HWND: keep the cache so capture
                                // preflight can fail fast with the explicit unresponsive error.
                                None => true,
                            };
                            if title_matches {
                                return Ok(hwnd);
                            }
                        }
                    }
                }
            }
            // Cache miss or stale HWND -> self-heal via fresh enumeration and reset sticky capture strategy.
            let hwnd = resolve_hwnd(window_id)?;
            let mut cache = self.hwnd_cache.lock().unwrap_or_else(|e| e.into_inner());
            let mut strat = self
                .capture_strategy
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            super::update_cached_hwnd_and_strategy(
                &mut cache,
                &mut strat,
                window_id,
                hwnd as usize,
            );
            Ok(hwnd)
        }

        pub fn input_mode(&self) -> PcInputMode {
            self.input_mode
        }

        fn effective_input_mode(&self) -> PcInputMode {
            match self.input_mode {
                PcInputMode::AutoFallback => {
                    if self.foreground_fallback.load(Ordering::Acquire) {
                        PcInputMode::ForegroundOnly
                    } else {
                        PcInputMode::BackgroundSupported
                    }
                }
                other => other,
            }
        }

        fn ensure_foreground_focus(hwnd: HWND) -> Result<(), InputDispatchResult> {
            let fg = unsafe { GetForegroundWindow() };
            if fg != hwnd {
                return Err(InputDispatchResult::dropped(
                    "target window is not foreground; refusing SendInput",
                ));
            }
            Ok(())
        }

        /// Check whether the target window is running at a higher UIPI privilege level than this
        /// process, which would silently block `SendInput` and `PostMessageW`.
        pub fn check_uipi_elevation(
            &self,
            window_id: &str,
        ) -> Result<UipiElevationStatus, MaaError> {
            let hwnd = resolve_hwnd(window_id)?;
            Ok(check_hwnd_uipi_status(hwnd))
        }
    }

    impl PcWindowBackend for Win32WindowBackend {
        fn discover_windows(&self) -> Result<Vec<SurfaceTarget>, MaaError> {
            let candidates = enumerate_candidates()?;
            Ok(candidates
                .into_iter()
                .filter(|c| c.visible && c.client_width > 0 && c.client_height > 0)
                .map(|c| SurfaceTarget {
                    surface_id: format!("hwnd:0x{:x}", c.hwnd),
                    provider: "pc_window".to_string(),
                    address: Some(format!("hwnd:0x{:x}", c.hwnd)),
                    label: Some(c.title),
                })
                .collect())
        }

        fn query_metrics(&self, window_id: &str) -> Result<PcWindowMetrics, MaaError> {
            let hwnd = self.resolve_hwnd_cached(window_id)?;
            let (width, height) = read_client_size(hwnd);
            let mut origin = POINT { x: 0, y: 0 };
            let origin_ok = unsafe { ClientToScreen(hwnd, &mut origin) };
            if origin_ok == 0 {
                return Err(MaaError::new(
                    MaaCode::DeviceError,
                    "Win32 ClientToScreen failed",
                ));
            }
            let dpi = unsafe { GetDpiForWindow(hwnd) };
            let dpi = if dpi == 0 { 96 } else { dpi };
            let visible = unsafe { IsWindowVisible(hwnd) } != 0;
            let minimized = unsafe { IsIconic(hwnd) } != 0;
            let focused = unsafe { GetForegroundWindow() } == hwnd;
            let title = read_window_title_if_responsive(hwnd).unwrap_or_default();
            let client_rect =
                if let Some(child) = find_embedded_render_child(hwnd, origin, width, height) {
                    PcClientRect::new(
                        origin.x + child.rel_x,
                        origin.y + child.rel_y,
                        child.width,
                        child.height,
                        dpi,
                    )
                } else {
                    PcClientRect::new(origin.x, origin.y, width, height, dpi)
                };

            Ok(PcWindowMetrics {
                window_id: format!("hwnd:0x{:x}", hwnd as usize),
                title,
                client_rect,
                window_state: WindowState {
                    visibility: if visible {
                        WindowVisibility::Visible
                    } else {
                        WindowVisibility::Hidden
                    },
                    focus: if focused {
                        WindowFocus::Focused
                    } else {
                        WindowFocus::Unfocused
                    },
                    minimized: Some(minimized),
                },
                input_mode: self.input_mode,
                key_input_supported: true,
            })
        }

        fn capture_client_rgba(&self, window_id: &str) -> Result<Frame, MaaError> {
            let hwnd = self.resolve_hwnd_cached(window_id)?;
            let (width, height) = read_client_size(hwnd);
            if width == 0 || height == 0 {
                return Err(MaaError::new(
                    MaaCode::DeviceError,
                    format!("cannot capture zero-sized window client area {width}x{height}"),
                ));
            }

            let window_dc = unsafe { GetDC(hwnd) };
            if window_dc.is_null() {
                return Err(MaaError::new(
                    MaaCode::DeviceError,
                    "Win32 GetDC returned null",
                ));
            }
            let _window_dc_guard = WindowDcGuard {
                hwnd,
                hdc: window_dc,
            };

            let mut cache = self.dib_cache.lock().unwrap_or_else(|e| e.into_inner());
            let need_realloc = match cache.as_ref() {
                Some(buf) => buf.width != width || buf.height != height,
                None => true,
            };
            if need_realloc {
                *cache = None;
                *cache = Some(CachedDibBuffer::new(window_dc, width, height)?);
            }
            let dib = cache
                .as_ref()
                .ok_or_else(|| MaaError::new(MaaCode::DeviceError, "DIB cache unavailable"))?;

            let seq = self.frame_seq.fetch_add(1, Ordering::Relaxed) + 1;
            let frame_id = format!("win32-{seq}");
            let strategy = *self
                .capture_strategy
                .lock()
                .unwrap_or_else(|e| e.into_inner());

            let pw_skipped_unresponsive = Cell::new(false);
            let run_print =
                |dib: &CachedDibBuffer| -> Result<(bool, bool, Option<Frame>), MaaError> {
                    if !is_window_responsive(hwnd, PRINT_WINDOW_PREFLIGHT_TIMEOUT_MS) {
                        pw_skipped_unresponsive.set(true);
                        return Ok((false, true, None));
                    }
                    let ok = unsafe { PrintWindow(hwnd, dib.mem_dc, PW_CLIENT_FULL_CONTENT) } != 0;
                    if !ok {
                        return Ok((false, true, None));
                    }
                    let rgba = bgra_top_down_to_rgba(dib.as_slice(), width, height)?;
                    let f = Frame::new(frame_id.clone(), width, height, rgba);
                    let black = is_frame_all_black(&f);
                    Ok((true, black, Some(f)))
                };
            let run_bitblt =
                |dib: &CachedDibBuffer| -> Result<(bool, bool, Option<Frame>), MaaError> {
                    let ok = unsafe {
                        BitBlt(
                            dib.mem_dc,
                            0,
                            0,
                            width as i32,
                            height as i32,
                            window_dc,
                            0,
                            0,
                            SRCCOPY,
                        )
                    } != 0;
                    if !ok {
                        return Ok((false, true, None));
                    }
                    let rgba = bgra_top_down_to_rgba(dib.as_slice(), width, height)?;
                    let f = Frame::new(frame_id.clone(), width, height, rgba);
                    let black = is_frame_all_black(&f);
                    Ok((true, black, Some(f)))
                };
            // Third fallback for DirectX/Vulkan/Unity windows where both PrintWindow and
            // window-DC BitBlt return black: read the visible client rect from the DWM desktop DC.
            let run_desktop_bitblt =
                |dib: &CachedDibBuffer| -> Result<(bool, bool, Option<Frame>), MaaError> {
                    if unsafe { IsIconic(hwnd) != 0 || IsWindowVisible(hwnd) == 0 } {
                        return Ok((false, true, None));
                    }
                    let mut origin = POINT { x: 0, y: 0 };
                    if unsafe { ClientToScreen(hwnd, &mut origin) } == 0 {
                        return Ok((false, true, None));
                    }
                    let screen_dc = unsafe { GetDC(null_mut()) };
                    if screen_dc.is_null() {
                        return Ok((false, true, None));
                    }
                    let _screen_dc_guard = WindowDcGuard {
                        hwnd: null_mut(),
                        hdc: screen_dc,
                    };
                    let ok = unsafe {
                        BitBlt(
                            dib.mem_dc,
                            0,
                            0,
                            width as i32,
                            height as i32,
                            screen_dc,
                            origin.x,
                            origin.y,
                            SRCCOPY,
                        )
                    } != 0;
                    if !ok {
                        return Ok((false, true, None));
                    }
                    let rgba = bgra_top_down_to_rgba(dib.as_slice(), width, height)?;
                    let f = Frame::new(frame_id.clone(), width, height, rgba);
                    let black = is_frame_all_black(&f);
                    Ok((true, black, Some(f)))
                };

            let (pw_ok, pw_black, blt_ok, blt_black, mut desk_ok, mut desk_black, mut frame) =
                match strategy {
                    Win32CaptureStrategy::PrintWindowFirst => {
                        let (pw_ok, pw_black, mut f) = run_print(dib)?;
                        if !pw_ok || pw_black {
                            let (blt_ok, blt_black, bf) = run_bitblt(dib)?;
                            if blt_ok && (!blt_black || f.is_none()) {
                                f = bf;
                            }
                            (pw_ok, pw_black, blt_ok, blt_black, false, true, f)
                        } else {
                            (pw_ok, pw_black, false, true, false, true, f)
                        }
                    }
                    Win32CaptureStrategy::BitBltFirst => {
                        let (blt_ok, blt_black, mut f) = run_bitblt(dib)?;
                        if !blt_ok || blt_black {
                            let (pw_ok, pw_black, pf) = run_print(dib)?;
                            if pw_ok && (!pw_black || f.is_none()) {
                                f = pf;
                            }
                            (pw_ok, pw_black, blt_ok, blt_black, false, true, f)
                        } else {
                            (false, true, blt_ok, blt_black, false, true, f)
                        }
                    }
                    Win32CaptureStrategy::DesktopBitBltFirst => {
                        let (d_ok, d_black, mut f) = run_desktop_bitblt(dib)?;
                        if !d_ok || d_black {
                            let (pw_ok, pw_black, pf) = run_print(dib)?;
                            if pw_ok && !pw_black {
                                f = pf;
                                (pw_ok, pw_black, false, true, d_ok, d_black, f)
                            } else {
                                let (blt_ok, blt_black, bf) = run_bitblt(dib)?;
                                if blt_ok && !blt_black {
                                    f = bf;
                                } else if f.is_none() {
                                    f = pf.or(bf);
                                }
                                (pw_ok, pw_black, blt_ok, blt_black, d_ok, d_black, f)
                            }
                        } else {
                            (false, true, false, true, d_ok, d_black, f)
                        }
                    }
                };

            let still_black = frame.as_ref().map(is_frame_all_black).unwrap_or(true);
            if still_black && strategy != Win32CaptureStrategy::DesktopBitBltFirst {
                if let Ok((d_ok, d_black, df)) = run_desktop_bitblt(dib) {
                    desk_ok = d_ok;
                    desk_black = d_black;
                    if d_ok && (!d_black || frame.is_none()) {
                        frame = df;
                    }
                }
            }

            apply_capture_strategy_outcome(
                &mut self
                    .capture_strategy
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()),
                pw_skipped_unresponsive.get(),
                (pw_ok, pw_black, blt_ok, blt_black, desk_ok, desk_black),
            );

            if frame.is_none() && pw_skipped_unresponsive.get() {
                return Err(MaaError::new(
                    MaaCode::DeviceError,
                    "PC window is not responding (PrintWindow skipped to avoid blocking daemon)",
                ));
            }
            let captured = frame.ok_or_else(|| {
                MaaError::new(MaaCode::DeviceError, "Win32 capture produced no frame")
            })?;
            let mut origin = POINT { x: 0, y: 0 };
            if unsafe { ClientToScreen(hwnd, &mut origin) } != 0 {
                if let Some(child) = find_embedded_render_child(hwnd, origin, width, height) {
                    return Ok(crop_rgba_subrect(
                        captured,
                        child.rel_x as u32,
                        child.rel_y as u32,
                        child.width,
                        child.height,
                    ));
                }
            }
            Ok(captured)
        }

        fn send_tap(&self, window_id: &str, point: MappedPcPoint) -> InputDispatchResult {
            let hwnd = match self.resolve_hwnd_cached(window_id) {
                Ok(h) => h,
                Err(e) => return InputDispatchResult::dropped(e.message),
            };
            if let Err(denied) = ensure_uipi_compatible(hwnd, self.input_mode) {
                return denied;
            }
            if self.effective_input_mode() == PcInputMode::BackgroundSupported {
                let target_hwnd = resolve_background_target_hwnd(hwnd);
                let Some(lparam) = pack_win32_client_lparam(point.client_x, point.client_y) else {
                    return InputDispatchResult::dropped(format!(
                        "client point ({}, {}) out of Win32 LPARAM range",
                        point.client_x, point.client_y
                    ));
                };
                if let Err(msg) = post_msg(target_hwnd, WM_MOUSEMOVE, 0, lparam)
                    .and_then(|()| post_msg(target_hwnd, WM_LBUTTONDOWN, MK_LBUTTON_WPARAM, lparam))
                {
                    return InputDispatchResult::permission_denied(msg);
                }
                std::thread::sleep(Duration::from_millis(super::DEFAULT_TAP_DWELL_MS));
                return match post_msg(target_hwnd, WM_LBUTTONUP, 0, lparam) {
                    Ok(()) => InputDispatchResult::accepted(),
                    Err(msg) => InputDispatchResult::unknown(msg),
                };
            }

            if let Err(dropped) = Self::ensure_foreground_focus(hwnd) {
                return dropped;
            }
            let bounds = virtual_desktop_bounds();
            let Some((nx, ny)) =
                normalize_virtual_desktop_point(point.desktop_x, point.desktop_y, bounds)
            else {
                return InputDispatchResult::dropped(format!(
                    "screen point ({}, {}) outside virtual desktop {:?}",
                    point.desktop_x, point.desktop_y, bounds
                ));
            };
            let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
            if let Err(msg) = send_inputs(&[
                mouse_input(nx, ny, move_flags),
                mouse_input(nx, ny, MOUSEEVENTF_LEFTDOWN),
            ]) {
                return InputDispatchResult::permission_denied(msg);
            }
            std::thread::sleep(Duration::from_millis(super::DEFAULT_TAP_DWELL_MS));
            match send_inputs(&[mouse_input(nx, ny, MOUSEEVENTF_LEFTUP)]) {
                Ok(()) => InputDispatchResult::accepted(),
                Err(msg) => InputDispatchResult::unknown(msg),
            }
        }

        fn send_swipe(
            &self,
            window_id: &str,
            from: MappedPcPoint,
            to: MappedPcPoint,
            duration_ms: u64,
        ) -> InputDispatchResult {
            let hwnd = match self.resolve_hwnd_cached(window_id) {
                Ok(h) => h,
                Err(e) => return InputDispatchResult::dropped(e.message),
            };
            if let Err(denied) = ensure_uipi_compatible(hwnd, self.input_mode) {
                return denied;
            }
            if self.effective_input_mode() == PcInputMode::BackgroundSupported {
                let target_hwnd = resolve_background_target_hwnd(hwnd);
                let Some(from_lp) = pack_win32_client_lparam(from.client_x, from.client_y) else {
                    return InputDispatchResult::dropped("swipe start out of Win32 LPARAM range");
                };
                let Some(to_lp) = pack_win32_client_lparam(to.client_x, to.client_y) else {
                    return InputDispatchResult::dropped("swipe end out of Win32 LPARAM range");
                };
                if let Err(msg) = post_msg(target_hwnd, WM_MOUSEMOVE, 0, from_lp).and_then(|()| {
                    post_msg(target_hwnd, WM_LBUTTONDOWN, MK_LBUTTON_WPARAM, from_lp)
                }) {
                    return InputDispatchResult::permission_denied(msg);
                }
                let steps = interpolate_drag_steps(
                    (from.client_x, from.client_y),
                    (to.client_x, to.client_y),
                    duration_ms,
                );
                return match super::run_drag_steps_with_release(
                    steps,
                    |((sx, sy), sleep_ms)| {
                        if sleep_ms > 0 {
                            std::thread::sleep(Duration::from_millis(sleep_ms));
                        }
                        let lp = pack_win32_client_lparam(sx, sy).ok_or_else(|| {
                            format!("swipe waypoint ({sx}, {sy}) out of Win32 LPARAM range")
                        })?;
                        post_msg(target_hwnd, WM_MOUSEMOVE, MK_LBUTTON_WPARAM, lp)
                    },
                    || post_msg(target_hwnd, WM_LBUTTONUP, 0, to_lp),
                ) {
                    Ok(()) => InputDispatchResult::accepted(),
                    Err(msg) => InputDispatchResult::unknown(msg),
                };
            }

            if let Err(dropped) = Self::ensure_foreground_focus(hwnd) {
                return dropped;
            }
            let bounds = virtual_desktop_bounds();
            let Some((fx, fy)) =
                normalize_virtual_desktop_point(from.desktop_x, from.desktop_y, bounds)
            else {
                return InputDispatchResult::dropped("swipe start outside virtual desktop");
            };
            let Some((tx, ty)) =
                normalize_virtual_desktop_point(to.desktop_x, to.desktop_y, bounds)
            else {
                return InputDispatchResult::dropped("swipe end outside virtual desktop");
            };
            let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
            if let Err(msg) = send_inputs(&[
                mouse_input(fx, fy, move_flags),
                mouse_input(fx, fy, MOUSEEVENTF_LEFTDOWN),
            ]) {
                return InputDispatchResult::permission_denied(msg);
            }
            let up_flags = super::combine_absolute_mouse_up_flags(move_flags, MOUSEEVENTF_LEFTUP);
            let steps = interpolate_drag_steps(
                (from.desktop_x, from.desktop_y),
                (to.desktop_x, to.desktop_y),
                duration_ms,
            );
            match super::run_drag_steps_with_release(
                steps,
                |((sx, sy), sleep_ms)| {
                    if sleep_ms > 0 {
                        std::thread::sleep(Duration::from_millis(sleep_ms));
                    }
                    let (nx, ny) =
                        normalize_virtual_desktop_point(sx, sy, bounds).ok_or_else(|| {
                            format!("swipe waypoint ({sx}, {sy}) outside virtual desktop")
                        })?;
                    send_inputs(&[mouse_input(nx, ny, move_flags)])
                },
                || send_inputs(&[mouse_input(tx, ty, up_flags)]),
            ) {
                Ok(()) => InputDispatchResult::accepted(),
                Err(msg) => InputDispatchResult::unknown(msg),
            }
        }

        fn send_key(&self, window_id: &str, key: &str) -> InputDispatchResult {
            let Some(vk) = map_key_to_vk(key) else {
                return InputDispatchResult::unsupported(format!("unsupported Win32 key `{key}`"));
            };
            let hwnd = match self.resolve_hwnd_cached(window_id) {
                Ok(h) => h,
                Err(e) => return InputDispatchResult::dropped(e.message),
            };
            if let Err(denied) = ensure_uipi_compatible(hwnd, self.input_mode) {
                return denied;
            }
            if self.effective_input_mode() == PcInputMode::BackgroundSupported {
                let target_hwnd = resolve_background_target_hwnd(hwnd);
                if let Err(msg) = post_msg(target_hwnd, WM_KEYDOWN, WPARAM::from(vk), 1) {
                    return InputDispatchResult::permission_denied(msg);
                }
                std::thread::sleep(Duration::from_millis(super::DEFAULT_KEY_DWELL_MS));
                return match post_msg(target_hwnd, WM_KEYUP, WPARAM::from(vk), WM_KEYUP_LPARAM) {
                    Ok(()) => InputDispatchResult::accepted(),
                    Err(msg) => InputDispatchResult::unknown(msg),
                };
            }

            if let Err(dropped) = Self::ensure_foreground_focus(hwnd) {
                return dropped;
            }
            let down = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: 0,
                        dwFlags: 0,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            let up = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: 0,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            if let Err(msg) = send_inputs(&[down]) {
                return InputDispatchResult::permission_denied(msg);
            }
            std::thread::sleep(Duration::from_millis(super::DEFAULT_KEY_DWELL_MS));
            match send_inputs(&[up]) {
                Ok(()) => InputDispatchResult::accepted(),
                Err(msg) => InputDispatchResult::unknown(msg),
            }
        }

        fn request_foreground_fallback(&self) {
            self.foreground_fallback.store(true, Ordering::Release);
        }

        fn reset_foreground_fallback(&self) {
            self.foreground_fallback.store(false, Ordering::Release);
        }

        fn probe_uipi_status(&self, window_id: &str) -> Option<UipiElevationStatus> {
            self.resolve_hwnd_cached(window_id)
                .ok()
                .map(check_hwnd_uipi_status)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::is_window_responsive;

        #[test]
        fn is_window_responsive_rejects_null_hwnd() {
            assert!(!is_window_responsive(std::ptr::null_mut(), 50));
        }
    }
}

#[cfg(target_os = "windows")]
pub use win32_impl::Win32WindowBackend;
