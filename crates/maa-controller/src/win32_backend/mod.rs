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

#[cfg(windows)]
mod win32_impl;
#[cfg(windows)]
pub use win32_impl::*;

#[cfg(test)]
mod tests;
