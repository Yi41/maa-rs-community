//! Multi-resolution frame, viewport, and template normalization against the 1280x720 MAA baseline.
//!
//! Designed for both Android/emulator and PC-side execution:
//! - **Dual-track vision**:
//!   - Template matching uses `prepare_template_frame` (`INTER_AREA` downscale to baseline,
//!     4x–9x faster on 2K/4K PC screens, smooths out high-DPI sharpening, and maps matched rects
//!     back to native frame pixel coordinates).
//!   - OCR keeps the crisp native high-resolution frame and crops ROIs using
//!     `ViewportTransform::baseline_rect_to_source_clamped`.
//! - **PC letterbox / pillarbox resilience**: on non-16:9 frames (e.g. 16:10 laptop `2560x1600`
//!   or 21:9 ultrawide `3440x1440`), `detect_letterbox_viewport` safely strips uniform pure-black
//!   bars only when doing so improves aspect-ratio proximity to 16:9 and preserves >= 40% area
//!   (never falsely cropping dark 16:9 loading screens).
//! - **Zero-overhead 1280x720 fast path**: exact `1280x720` frames borrow `&Frame` with zero
//!   resampling, zero allocation, and bit-identical behavior.

use std::borrow::Cow;

use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
#[cfg(feature = "opencv-oracle")]
use opencv::core::{Mat, Scalar, Size, CV_8UC3, CV_8UC4};
#[cfg(feature = "opencv-oracle")]
use opencv::imgproc;
#[cfg(feature = "opencv-oracle")]
use opencv::prelude::*;

use crate::template::TemplateData;

/// Canonical MAA baseline width in pixels.
pub const BASELINE_WIDTH: u32 = 1280;
/// Canonical MAA baseline height in pixels.
pub const BASELINE_HEIGHT: u32 = 720;
/// Minimum frame dimensions considered usable for vision recognition (guards minimized PC windows).
pub const MIN_USABLE_FRAME_WIDTH: u32 = 64;
pub const MIN_USABLE_FRAME_HEIGHT: u32 = 64;

#[cfg(feature = "opencv-oracle")]
fn vision_err(e: impl std::fmt::Display) -> MaaError {
    MaaError::new(MaaCode::VisionError, format!("opencv resize error: {e}"))
}

/// Mapping between an arbitrary frame (or viewport) resolution and its MAA canonical baseline size.
///
/// Aspect-ratio policy:
/// - Exact 16:9 (`1280x720`, `1600x900`, `1920x1080`, `2560x1440`, ...): `1280x720`
/// - Wider than 16:9 (e.g. 21:9 `2560x1080`): short side normalized to `720`, width scaled proportionally
/// - Narrower than 16:9 (e.g. 4:3 `1440x1080`, 16:10 `1920x1200`): long side normalized to `1280`, height scaled proportionally
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameScale {
    pub src_w: u32,
    pub src_h: u32,
    pub norm_w: u32,
    pub norm_h: u32,
    /// `src_w / norm_w`
    pub scale_x: f64,
    /// `src_h / norm_h`
    pub scale_y: f64,
}

impl FrameScale {
    pub fn for_baseline(src_w: u32, src_h: u32) -> Result<Self, MaaError> {
        if src_w == 0 || src_h == 0 {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                format!("frame resolution must be positive, got {src_w}x{src_h}"),
            ));
        }
        if src_w == BASELINE_WIDTH && src_h == BASELINE_HEIGHT {
            return Ok(Self {
                src_w,
                src_h,
                norm_w: BASELINE_WIDTH,
                norm_h: BASELINE_HEIGHT,
                scale_x: 1.0,
                scale_y: 1.0,
            });
        }
        let lhs = u64::from(src_w) * u64::from(BASELINE_HEIGHT);
        let rhs = u64::from(src_h) * u64::from(BASELINE_WIDTH);
        let (norm_w, norm_h) = if lhs == rhs {
            (BASELINE_WIDTH, BASELINE_HEIGHT)
        } else if lhs > rhs {
            let nw = ((src_w as f64) * (BASELINE_HEIGHT as f64) / (src_h as f64))
                .round()
                .max(1.0) as u32;
            (nw, BASELINE_HEIGHT)
        } else {
            let nh = ((src_h as f64) * (BASELINE_WIDTH as f64) / (src_w as f64))
                .round()
                .max(1.0) as u32;
            (BASELINE_WIDTH, nh)
        };
        Ok(Self {
            src_w,
            src_h,
            norm_w,
            norm_h,
            scale_x: src_w as f64 / norm_w as f64,
            scale_y: src_h as f64 / norm_h as f64,
        })
    }

    pub fn is_identity(&self) -> bool {
        self.src_w == self.norm_w && self.src_h == self.norm_h
    }

    /// Maps a rectangle in normalized baseline coordinates back to source (viewport-local) pixels.
    pub fn rect_to_source(&self, norm_rect: Rect) -> Rect {
        if self.is_identity() {
            return norm_rect;
        }
        Rect::new(
            (norm_rect.x as f64 * self.scale_x).round() as i32,
            (norm_rect.y as f64 * self.scale_y).round() as i32,
            (norm_rect.w as f64 * self.scale_x).round().max(1.0) as i32,
            (norm_rect.h as f64 * self.scale_y).round().max(1.0) as i32,
        )
    }

    /// Maps a rectangle in source (viewport-local) coordinates into normalized baseline pixels.
    pub fn rect_to_normalized(&self, src_rect: Rect) -> Rect {
        if self.is_identity() {
            return src_rect;
        }
        Rect::new(
            (src_rect.x as f64 / self.scale_x).round() as i32,
            (src_rect.y as f64 / self.scale_y).round() as i32,
            (src_rect.w as f64 / self.scale_x).round().max(1.0) as i32,
            (src_rect.h as f64 / self.scale_y).round().max(1.0) as i32,
        )
    }

    /// Maps a point `(x, y)` in normalized baseline coordinates to source (viewport-local) coordinates.
    pub fn point_to_source(&self, x: f64, y: f64) -> (f64, f64) {
        if self.is_identity() {
            (x, y)
        } else {
            (x * self.scale_x, y * self.scale_y)
        }
    }

    /// Maps a point `(x, y)` in source (viewport-local) coordinates to normalized baseline coordinates.
    pub fn point_to_normalized(&self, x: f64, y: f64) -> (f64, f64) {
        if self.is_identity() {
            (x, y)
        } else {
            (x / self.scale_x, y / self.scale_y)
        }
    }

    /// Computes scaled template dimensions `(w, h)` for matching directly in source frame pixels.
    pub fn scaled_template_size(&self, tpl_w: i32, tpl_h: i32) -> (i32, i32) {
        if self.is_identity() {
            return (tpl_w, tpl_h);
        }
        let sw = ((tpl_w as f64) * self.scale_x).round().max(1.0) as i32;
        let sh = ((tpl_h as f64) * self.scale_y).round().max(1.0) as i32;
        (sw, sh)
    }
}

/// Active game viewport inside a captured frame plus its baseline scale transform.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportTransform {
    /// Active content region in native frame pixel coordinates.
    pub viewport: Rect,
    /// Baseline scale of `viewport.w x viewport.h`.
    pub scale: FrameScale,
}

impl ViewportTransform {
    /// Builds a `ViewportTransform` for `frame`, automatically detecting pure-black letterbox or
    /// pillarbox bars on non-16:9 frames while staying zero-overhead on 16:9 frames.
    pub fn from_frame(frame: &Frame) -> Result<Self, MaaError> {
        if frame.width == 0 || frame.height == 0 {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                format!(
                    "frame resolution must be positive, got {}x{}",
                    frame.width, frame.height
                ),
            ));
        }
        let viewport = detect_letterbox_viewport(frame);
        Self::from_viewport(viewport)
    }

    /// Builds a `ViewportTransform` from an explicitly known active game viewport rectangle
    /// (for example a PC Window Capture client area).
    pub fn from_viewport(viewport: Rect) -> Result<Self, MaaError> {
        if viewport.w <= 0 || viewport.h <= 0 {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                format!("viewport dimensions must be positive, got {:?}", viewport),
            ));
        }
        let scale = FrameScale::for_baseline(viewport.w as u32, viewport.h as u32)?;
        Ok(Self { viewport, scale })
    }

    pub fn is_identity(&self) -> bool {
        self.viewport.x == 0 && self.viewport.y == 0 && self.scale.is_identity()
    }

    /// Maps a 1280x720-baseline rectangle into native frame pixel coordinates (including viewport origin).
    pub fn baseline_rect_to_source(&self, base_rect: Rect) -> Rect {
        let local = base_rect.scale_from_baseline(self.viewport.w, self.viewport.h);
        Rect::new(
            self.viewport.x + local.x,
            self.viewport.y + local.y,
            local.w,
            local.h,
        )
    }

    /// Maps a 1280x720-baseline rectangle into native frame pixel coordinates, clamped to frame bounds.
    pub fn baseline_rect_to_source_clamped(
        &self,
        base_rect: Rect,
        frame_w: i32,
        frame_h: i32,
    ) -> Option<Rect> {
        if frame_w <= 0 || frame_h <= 0 {
            return None;
        }
        self.baseline_rect_to_source(base_rect)
            .clamp_to(frame_w, frame_h)
    }

    /// Maps a relative 1280x720-baseline offset (`rectMove`) into native frame pixels without
    /// adding the viewport origin.
    pub fn baseline_offset_to_source(&self, delta: Rect) -> Rect {
        delta.scale_from_baseline(self.viewport.w, self.viewport.h)
    }

    /// Maps a 1280x720-baseline ROI into normalized template-frame coordinates, clamped to
    /// `norm_w x norm_h`.
    pub fn baseline_roi_to_normalized_clamped(&self, base_roi: Rect) -> Option<Rect> {
        let nw = self.scale.norm_w as i32;
        let nh = self.scale.norm_h as i32;
        base_roi.scale_from_baseline(nw, nh).clamp_to(nw, nh)
    }

    /// Maps a rectangle in normalized template-frame coordinates back to native frame pixels.
    pub fn rect_to_source(&self, norm_rect: Rect) -> Rect {
        let local = self.scale.rect_to_source(norm_rect);
        Rect::new(
            self.viewport.x + local.x,
            self.viewport.y + local.y,
            local.w,
            local.h,
        )
    }

    /// Maps a point in normalized template-frame coordinates back to native frame pixels.
    pub fn point_to_source(&self, x: f64, y: f64) -> (f64, f64) {
        let (lx, ly) = self.scale.point_to_source(x, y);
        (self.viewport.x as f64 + lx, self.viewport.y as f64 + ly)
    }
}

/// Prepared frame ready for baseline 1280x720 template matching plus its native coordinate transform.
#[derive(Debug, Clone)]
pub struct PreparedTemplateFrame<'a> {
    frame: Cow<'a, Frame>,
    transform: ViewportTransform,
}

impl<'a> PreparedTemplateFrame<'a> {
    pub fn frame(&self) -> &Frame {
        self.frame.as_ref()
    }

    pub fn transform(&self) -> &ViewportTransform {
        &self.transform
    }
}

/// Detects a uniform non-black top title/tab bar (20..=96px) on a custom-chrome emulator window
/// whose remaining height matches exact 16:9 (for example MuMu 1280x760 = 40px bar + 1280x720).
fn detect_top_chrome_bar(rgba: &[u8], w: usize, h: usize, stride_x: usize) -> Option<Rect> {
    let expected_h = (w * 9 + 8) / 16;
    if expected_h < 180 || h <= expected_h {
        return None;
    }
    let excess = h - expected_h;
    if !(20..=96).contains(&excess) {
        return None;
    }
    let ar_err = ((w as f64) / (expected_h as f64) - (16.0 / 9.0)).abs();
    if ar_err > 0.005 {
        return None;
    }
    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();
    let max_bar_y = excess.saturating_sub(2).max(1);
    let sample_rows = [
        (excess / 4).clamp(1, max_bar_y),
        (excess / 2).clamp(1, max_bar_y),
        ((excess * 3) / 4).clamp(1, max_bar_y),
    ];
    for y in sample_rows {
        let row = y * w * 4;
        let mut x = 0;
        while x < w {
            let idx = row + x * 4;
            rs.push(rgba[idx]);
            gs.push(rgba[idx + 1]);
            bs.push(rgba[idx + 2]);
            x += stride_x;
        }
    }
    if rs.is_empty() {
        return None;
    }
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = rs.len() / 2;
    let (mr, mg, mb) = (rs[mid], gs[mid], bs[mid]);
    let bar_lum = mr.max(mg).max(mb);
    if bar_lum <= 8 {
        return None;
    }
    // Use a tighter L1 tolerance for dark-theme titlebars (e.g. #141414) so dark game
    // loading screens (RGB 0..=8) below the bar are still cleanly distinguished from it.
    let color_tol = if bar_lum < 40 { 15 } else { 42 };
    let close_to_bar = |idx: usize| -> bool {
        let dr = i32::from(rgba[idx]).abs_diff(i32::from(mr));
        let dg = i32::from(rgba[idx + 1]).abs_diff(i32::from(mg));
        let db = i32::from(rgba[idx + 2]).abs_diff(i32::from(mb));
        dr + dg + db <= color_tol
    };
    let mut bar_total = 0usize;
    let mut bar_match = 0usize;
    let y_end = excess.saturating_sub(2).max(2);
    for y in (1..y_end).step_by(3) {
        let row = y * w * 4;
        let mut sx = 0;
        while sx < w {
            bar_total += 1;
            if close_to_bar(row + sx * 4) {
                bar_match += 1;
            }
            sx += stride_x;
        }
    }
    if bar_total == 0 || bar_match * 10 < bar_total * 6 {
        return None;
    }
    let below_rows = [
        (excess + 2).min(h - 1),
        (excess + 6).min(h - 1),
        (excess + 12).min(h - 1),
    ];
    let mut below_total = 0usize;
    let mut below_match = 0usize;
    for check_y in below_rows {
        let check_row = check_y * w * 4;
        let mut sx = 0;
        while sx < w {
            below_total += 1;
            if close_to_bar(check_row + sx * 4) {
                below_match += 1;
            }
            sx += stride_x;
        }
    }
    if below_total == 0 || below_match * 2 >= below_total {
        return None;
    }
    Some(Rect::new(0, excess as i32, w as i32, expected_h as i32))
}

fn is_black_pixel(rgba: &[u8], idx: usize) -> bool {
    rgba[idx] <= 8 && rgba[idx + 1] <= 8 && rgba[idx + 2] <= 8
}

fn is_black_row(rgba: &[u8], w: usize, y: usize, stride: usize) -> bool {
    let row = y * w * 4;
    let mut x = 0;
    while x < w {
        if !is_black_pixel(rgba, row + x * 4) {
            return false;
        }
        x += stride;
    }
    w == 0 || is_black_pixel(rgba, row + (w - 1) * 4)
}

fn is_black_col(rgba: &[u8], w: usize, h: usize, x: usize, stride: usize) -> bool {
    let mut y = 0;
    while y < h {
        if !is_black_pixel(rgba, (y * w + x) * 4) {
            return false;
        }
        y += stride;
    }
    h == 0 || is_black_pixel(rgba, ((h - 1) * w + x) * 4)
}

/// Detects pure-black letterbox (top/bottom) or pillarbox (left/right) bars on non-16:9 PC frames.
///
/// Safety invariants:
/// - Exact 16:9 frames immediately return `Rect::full(w, h)` (never cropping dark loading screens).
/// - Requires remaining region >= 320x180 and >= 40% of total frame area.
/// - Only strips bars when doing so brings the aspect ratio strictly closer to 16:9.
pub fn detect_letterbox_viewport(frame: &Frame) -> Rect {
    let fw = frame.width as i32;
    let fh = frame.height as i32;
    let full = Rect::full(fw, fh);
    if !frame.is_valid() || frame.width < 320 || frame.height < 180 {
        return full;
    }
    // Fast-path: exact 16:9 needs no letterbox stripping.
    if u64::from(frame.width) * 9 == u64::from(frame.height) * 16 {
        return full;
    }

    let w = frame.width as usize;
    let h = frame.height as usize;
    let stride_x = (w / 128).max(4);
    let stride_y = (h / 128).max(4);

    let mut top = 0usize;
    while top < h && is_black_row(&frame.rgba, w, top, stride_x) {
        top += 1;
    }
    if top == h {
        // Entire frame is black (e.g. loading screen): never crop to empty.
        return full;
    }
    let mut bottom = h;
    while bottom > top && is_black_row(&frame.rgba, w, bottom - 1, stride_x) {
        bottom -= 1;
    }

    let mut left = 0usize;
    while left < w && is_black_col(&frame.rgba, w, h, left, stride_y) {
        left += 1;
    }
    let mut right = w;
    while right > left && is_black_col(&frame.rgba, w, h, right - 1, stride_y) {
        right -= 1;
    }

    if !(top == 0 && bottom == h && left == 0 && right == w) {
        let vw = right.saturating_sub(left);
        let vh = bottom.saturating_sub(top);
        if vw >= 320 && vh >= 180 && (vw * vh * 5) >= (w * h * 2) {
            let target_ar = 16.0 / 9.0;
            let orig_ar = (w as f64) / (h as f64);
            let crop_ar = (vw as f64) / (vh as f64);
            let orig_err = (orig_ar - target_ar).abs();
            let crop_err = (crop_ar - target_ar).abs();
            if crop_err + 1e-3 < orig_err {
                return Rect::new(left as i32, top as i32, vw as i32, vh as i32);
            }
        }
    }

    // Fallback for single-HWND custom-chrome emulators (e.g. MuMu 1280x760 with a 40px top
    // light/gray tab bar): only after black letterbox/pillarbox stripping finds no valid crop
    // (so a genuine bottom black bar is never folded into the top chrome height), detect a
    // uniform non-black top chrome strip when no top/side black bars exist.
    if top == 0 && left == 0 && right == w {
        if let Some(chrome_rect) = detect_top_chrome_bar(&frame.rgba, w, h, stride_x) {
            return chrome_rect;
        }
    }

    full
}

/// Crops an RGBA `Frame` to `region` (clamped to frame bounds).
pub fn crop_frame(frame: &Frame, region: Rect) -> Result<Frame, MaaError> {
    if !frame.is_valid() {
        return Err(MaaError::new(
            MaaCode::VisionError,
            format!(
                "invalid frame {}: {}x{} but {} bytes",
                frame.id,
                frame.width,
                frame.height,
                frame.rgba.len()
            ),
        ));
    }
    let fw = frame.width as i32;
    let fh = frame.height as i32;
    let clamped = region.clamp_to(fw, fh).ok_or_else(|| {
        MaaError::new(
            MaaCode::InvalidParams,
            format!(
                "crop region {:?} does not intersect frame {}x{}",
                region, fw, fh
            ),
        )
    })?;
    if clamped == Rect::full(fw, fh) {
        return Ok(frame.clone());
    }
    let cw = clamped.w as usize;
    let ch = clamped.h as usize;
    let src_stride = frame.width as usize * 4;
    let row_bytes = cw * 4;
    let mut out = Vec::with_capacity(cw * ch * 4);
    for y in 0..ch {
        let sy = (clamped.y as usize + y) * src_stride + (clamped.x as usize) * 4;
        out.extend_from_slice(&frame.rgba[sy..sy + row_bytes]);
    }
    let mut cropped = Frame::new(
        format!("{}#vp_{}x{}", frame.id, clamped.w, clamped.h),
        clamped.w as u32,
        clamped.h as u32,
        out,
    );
    cropped.captured_at = frame.captured_at.clone();
    Ok(cropped)
}

#[cfg(feature = "opencv-oracle")]
fn choose_interpolation(src_w: i32, src_h: i32, dst_w: i32, dst_h: i32) -> i32 {
    if dst_w < src_w || dst_h < src_h {
        imgproc::INTER_AREA
    } else {
        imgproc::INTER_LINEAR
    }
}

/// Resizes an RGBA `Frame` to `target_w x target_h` using the pure-Rust separable resizer
/// (`INTER_AREA` for downscaling, `INTER_LINEAR` for upscaling). Identity size returns a clone
/// without resampling.
pub fn resize_frame(frame: &Frame, target_w: u32, target_h: u32) -> Result<Frame, MaaError> {
    if !frame.is_valid() {
        return Err(MaaError::new(
            MaaCode::VisionError,
            format!(
                "invalid frame {}: {}x{} but {} bytes",
                frame.id,
                frame.width,
                frame.height,
                frame.rgba.len()
            ),
        ));
    }
    if target_w == 0 || target_h == 0 {
        return Err(MaaError::new(
            MaaCode::InvalidParams,
            format!("target resize dimensions must be positive, got {target_w}x{target_h}"),
        ));
    }
    if frame.width == target_w && frame.height == target_h {
        return Ok(frame.clone());
    }

    let interp = crate::pure_resize::choose_resize_interp(
        frame.width as usize,
        frame.height as usize,
        target_w as usize,
        target_h as usize,
    );
    let out_bytes = crate::pure_resize::resize_rgba(
        &frame.rgba,
        frame.width as usize,
        frame.height as usize,
        target_w as usize,
        target_h as usize,
        interp,
    );

    let mut out = Frame::new(
        format!("{}#norm_{}x{}", frame.id, target_w, target_h),
        target_w,
        target_h,
        out_bytes,
    );
    out.captured_at = frame.captured_at.clone();
    Ok(out)
}

/// OpenCV oracle implementation of [`resize_frame`], available under `--features opencv-oracle`.
#[cfg(feature = "opencv-oracle")]
pub fn resize_frame_opencv(frame: &Frame, target_w: u32, target_h: u32) -> Result<Frame, MaaError> {
    if !frame.is_valid() {
        return Err(MaaError::new(
            MaaCode::VisionError,
            format!(
                "invalid frame {}: {}x{} but {} bytes",
                frame.id,
                frame.width,
                frame.height,
                frame.rgba.len()
            ),
        ));
    }
    if target_w == 0 || target_h == 0 {
        return Err(MaaError::new(
            MaaCode::InvalidParams,
            format!("target resize dimensions must be positive, got {target_w}x{target_h}"),
        ));
    }
    if frame.width == target_w && frame.height == target_h {
        return Ok(frame.clone());
    }

    let sw = frame.width as i32;
    let sh = frame.height as i32;
    let dw = target_w as i32;
    let dh = target_h as i32;

    let mut src_mat =
        Mat::new_rows_cols_with_default(sh, sw, CV_8UC4, Scalar::all(0.0)).map_err(vision_err)?;
    src_mat
        .data_bytes_mut()
        .map_err(vision_err)?
        .copy_from_slice(&frame.rgba);

    let mut dst_mat = Mat::default();
    let interp = choose_interpolation(sw, sh, dw, dh);
    imgproc::resize(&src_mat, &mut dst_mat, Size::new(dw, dh), 0.0, 0.0, interp)
        .map_err(vision_err)?;

    let out_bytes = if dst_mat.is_continuous() {
        dst_mat.data_bytes().map_err(vision_err)?.to_vec()
    } else {
        let mut continuous = Mat::default();
        dst_mat.copy_to(&mut continuous).map_err(vision_err)?;
        continuous.data_bytes().map_err(vision_err)?.to_vec()
    };

    let mut out = Frame::new(
        format!("{}#norm_{}x{}", frame.id, target_w, target_h),
        target_w,
        target_h,
        out_bytes,
    );
    out.captured_at = frame.captured_at.clone();
    Ok(out)
}

/// Normalizes `frame` to the MAA canonical baseline resolution (1280x720 for 16:9) and returns
/// both the normalized frame and its `FrameScale` coordinate mapping.
pub fn normalize_frame_to_baseline(frame: &Frame) -> Result<(Frame, FrameScale), MaaError> {
    if !frame.is_valid() {
        return Err(MaaError::new(
            MaaCode::VisionError,
            format!(
                "invalid frame {}: {}x{} but {} bytes",
                frame.id,
                frame.width,
                frame.height,
                frame.rgba.len()
            ),
        ));
    }
    let scale = FrameScale::for_baseline(frame.width, frame.height)?;
    if scale.is_identity() {
        return Ok((frame.clone(), scale));
    }
    let normalized = resize_frame(frame, scale.norm_w, scale.norm_h)?;
    Ok((normalized, scale))
}

/// Prepares `frame` for fast, high-stability baseline template matching:
/// - Exact `1280x720` borrows `frame` with zero copy and zero OpenCV calls.
/// - Higher/lower resolutions crop any detected PC letterbox/pillarbox viewport and normalize once
///   with `INTER_AREA` / `INTER_LINEAR` to canonical baseline dimensions.
pub fn prepare_template_frame<'a>(frame: &'a Frame) -> Result<PreparedTemplateFrame<'a>, MaaError> {
    if !frame.is_valid() {
        return Err(MaaError::new(
            MaaCode::VisionError,
            format!(
                "invalid frame {}: {}x{} but {} bytes",
                frame.id,
                frame.width,
                frame.height,
                frame.rgba.len()
            ),
        ));
    }
    let transform = ViewportTransform::from_frame(frame)?;
    if transform.is_identity() {
        return Ok(PreparedTemplateFrame {
            frame: Cow::Borrowed(frame),
            transform,
        });
    }
    let full = Rect::full(frame.width as i32, frame.height as i32);
    let active = if transform.viewport != full {
        Cow::Owned(crop_frame(frame, transform.viewport)?)
    } else {
        Cow::Borrowed(frame)
    };
    let normalized = if transform.scale.is_identity() {
        active
    } else {
        Cow::Owned(resize_frame(
            active.as_ref(),
            transform.scale.norm_w,
            transform.scale.norm_h,
        )?)
    };
    Ok(PreparedTemplateFrame {
        frame: normalized,
        transform,
    })
}

/// Resizes a BGR `TemplateData` to `target_w x target_h` using the pure-Rust separable resizer
/// (`INTER_AREA` when downscaling, `INTER_LINEAR` when upscaling). Identity size returns a clone
/// with no resampling.
pub fn scale_template(
    templ: &TemplateData,
    target_w: i32,
    target_h: i32,
) -> Result<TemplateData, MaaError> {
    if !templ.has_valid_bgr_len() {
        return Err(MaaError::new(
            MaaCode::VisionError,
            format!("invalid template data: {}", templ.name),
        ));
    }
    if target_w <= 0 || target_h <= 0 {
        return Err(MaaError::new(
            MaaCode::InvalidParams,
            format!("scaled template dimensions must be positive, got {target_w}x{target_h}"),
        ));
    }
    if templ.width == target_w && templ.height == target_h {
        return Ok(templ.clone());
    }

    let interp = crate::pure_resize::choose_resize_interp(
        templ.width as usize,
        templ.height as usize,
        target_w as usize,
        target_h as usize,
    );
    let out_bgr = crate::pure_resize::resize_bgr(
        &templ.bgr,
        templ.width as usize,
        templ.height as usize,
        target_w as usize,
        target_h as usize,
        interp,
    );

    Ok(TemplateData::from_bgr(
        templ.name.clone(),
        target_w,
        target_h,
        out_bgr,
    ))
}

/// OpenCV oracle implementation of [`scale_template`], available under `--features opencv-oracle`.
#[cfg(feature = "opencv-oracle")]
pub fn scale_template_opencv(
    templ: &TemplateData,
    target_w: i32,
    target_h: i32,
) -> Result<TemplateData, MaaError> {
    if !templ.has_valid_bgr_len() {
        return Err(MaaError::new(
            MaaCode::VisionError,
            format!("invalid template data: {}", templ.name),
        ));
    }
    if target_w <= 0 || target_h <= 0 {
        return Err(MaaError::new(
            MaaCode::InvalidParams,
            format!("scaled template dimensions must be positive, got {target_w}x{target_h}"),
        ));
    }
    if templ.width == target_w && templ.height == target_h {
        return Ok(templ.clone());
    }

    let mut src_mat =
        Mat::new_rows_cols_with_default(templ.height, templ.width, CV_8UC3, Scalar::all(0.0))
            .map_err(vision_err)?;
    src_mat
        .data_bytes_mut()
        .map_err(vision_err)?
        .copy_from_slice(&templ.bgr);

    let mut dst_mat = Mat::default();
    let interp = choose_interpolation(templ.width, templ.height, target_w, target_h);
    imgproc::resize(
        &src_mat,
        &mut dst_mat,
        Size::new(target_w, target_h),
        0.0,
        0.0,
        interp,
    )
    .map_err(vision_err)?;

    let out_bgr = if dst_mat.is_continuous() {
        dst_mat.data_bytes().map_err(vision_err)?.to_vec()
    } else {
        let mut continuous = Mat::default();
        dst_mat.copy_to(&mut continuous).map_err(vision_err)?;
        continuous.data_bytes().map_err(vision_err)?.to_vec()
    };

    Ok(TemplateData::from_bgr(
        templ.name.clone(),
        target_w,
        target_h,
        out_bgr,
    ))
}

/// Scales a 1280x720-baseline `TemplateData` so it matches natively inside a `frame_w x frame_h` frame.
pub fn scale_template_for_frame(
    templ: &TemplateData,
    frame_w: u32,
    frame_h: u32,
) -> Result<TemplateData, MaaError> {
    let scale = FrameScale::for_baseline(frame_w, frame_h)?;
    if scale.is_identity() {
        return Ok(templ.clone());
    }
    let (tw, th) = scale.scaled_template_size(templ.width, templ.height);
    scale_template(templ, tw, th)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_letterbox_viewport_does_not_mix_bottom_black_bar_into_top_chrome() {
        let (w, h) = (1280usize, 760usize);
        let mut rgba = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) * 4;
                if y >= 720 {
                    rgba[idx] = 0;
                    rgba[idx + 1] = 0;
                    rgba[idx + 2] = 0;
                } else if y < 40 {
                    rgba[idx] = 180;
                    rgba[idx + 1] = 180;
                    rgba[idx + 2] = 180;
                } else {
                    rgba[idx] = ((x * 7 + y * 3) % 200 + 30) as u8;
                    rgba[idx + 1] = ((x * 5 + y * 11) % 200 + 30) as u8;
                    rgba[idx + 2] = ((x * 13 + y * 2) % 200 + 30) as u8;
                }
                rgba[idx + 3] = 255;
            }
        }
        let frame = Frame::new("bottom-bar", w as u32, h as u32, rgba);
        assert_eq!(
            detect_letterbox_viewport(&frame),
            Rect::new(0, 0, 1280, 720)
        );
    }

    #[test]
    fn detect_top_chrome_bar_resists_single_row_border_and_separator_noise() {
        let (w, h) = (1280usize, 760usize);
        let mut rgba = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) * 4;
                if y <= 1 {
                    rgba[idx] = 250;
                    rgba[idx + 1] = 250;
                    rgba[idx + 2] = 250;
                } else if y < 40 {
                    rgba[idx] = 52;
                    rgba[idx + 1] = 56;
                    rgba[idx + 2] = 64;
                } else {
                    rgba[idx] = ((x * 9 + y * 5) % 180 + 40) as u8;
                    rgba[idx + 1] = ((x * 3 + y * 7) % 180 + 40) as u8;
                    rgba[idx + 2] = ((x * 11 + y * 3) % 180 + 40) as u8;
                }
                rgba[idx + 3] = 255;
            }
        }
        let frame = Frame::new("chrome-noisy-border", w as u32, h as u32, rgba);
        assert_eq!(
            detect_letterbox_viewport(&frame),
            Rect::new(0, 40, 1280, 720)
        );

        let mut flat = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) * 4;
                if y == 42 {
                    flat[idx] = 220;
                    flat[idx + 1] = 30;
                    flat[idx + 2] = 30;
                } else {
                    flat[idx] = 90;
                    flat[idx + 1] = 95;
                    flat[idx + 2] = 100;
                }
                flat[idx + 3] = 255;
            }
        }
        let flat_frame = Frame::new("uniform-with-line", w as u32, h as u32, flat);
        assert_eq!(
            detect_letterbox_viewport(&flat_frame),
            Rect::new(0, 0, 1280, 760)
        );
    }

    #[test]
    fn scale_template_rejects_overflowing_dimensions() {
        let bad = TemplateData::from_bgr("overflow", 50_000, 50_000, Vec::new());
        assert!(scale_template(&bad, 64, 64).is_err());
    }
}
