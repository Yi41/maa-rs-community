//! Windows desktop window backend (`PcWindowBackend`) and cross-platform Win32 helpers.
//!
//! Pure coordinate/pixel/selector math lives outside `#[cfg(target_os = "windows")]` so it is
//! continuously unit-tested on Linux as well as Windows. All Win32 FFI calls are isolated in the
//! `win32_impl` submodule behind RAII GDI guards so handles never leak on error paths.

use maa_types::error::{MaaCode, MaaError};
use serde_json::json;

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

/// Convert a top-down 32-bit BGRA DIB buffer (`biHeight = -(height as i32)`) into tightly packed
/// RGBA with opaque alpha (`255`).
pub fn bgra_top_down_to_rgba(bgra: &[u8], width: u32, height: u32) -> Result<Vec<u8>, MaaError> {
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
    let mut rgba = vec![0u8; expected];
    for i in (0..expected).step_by(4) {
        rgba[i] = bgra[i + 2];
        rgba[i + 1] = bgra[i + 1];
        rgba[i + 2] = bgra[i];
        rgba[i + 3] = 255;
    }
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
