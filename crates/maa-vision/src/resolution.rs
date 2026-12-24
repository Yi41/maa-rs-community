//! Multi-resolution frame and template normalization against the 1280x720 MAA baseline.
//!
//! Official MAA resources (`resource/template/*.png` and task `roi` / `specificRect` entries)
//! are authored at 1280x720. When a device or emulator delivers frames at another resolution
//! (e.g. 1600x900, 1920x1080, 2560x1440, 21:9 ultrawide, or 4:3 tablet), callers can either:
//! - normalize the frame to the MAA canonical baseline (`normalize_frame_to_baseline`), or
//! - scale the 1280x720 template to native frame resolution (`scale_template_for_frame` /
//!   `TemplateLibrary::get_or_load_scaled`) and match in native pixel space.
//!
//! At 1280x720 both paths are zero-copy / identity and produce bit-identical results.

use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use opencv::core::{self, Mat, Scalar, Size, CV_8UC3, CV_8UC4};
use opencv::imgproc;
use opencv::prelude::*;

use crate::template::TemplateData;

/// Canonical MAA baseline width in pixels.
pub const BASELINE_WIDTH: u32 = 1280;
/// Canonical MAA baseline height in pixels.
pub const BASELINE_HEIGHT: u32 = 720;

fn vision_err(e: impl std::fmt::Display) -> MaaError {
    MaaError::new(MaaCode::VisionError, format!("opencv resize error: {e}"))
}

/// Mapping between an arbitrary frame resolution and its MAA canonical baseline size.
///
/// Aspect-ratio policy (matching upstream MAA):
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
            // Wider than 16:9: fix height to 720
            let nw = ((src_w as f64) * (BASELINE_HEIGHT as f64) / (src_h as f64))
                .round()
                .max(1.0) as u32;
            (nw, BASELINE_HEIGHT)
        } else {
            // Narrower than 16:9: fix width to 1280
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

    /// Maps a rectangle in normalized baseline coordinates back to original source frame pixels.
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

    /// Maps a rectangle in original source frame coordinates into normalized baseline pixels.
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

    /// Maps a point `(x, y)` in normalized baseline coordinates to source frame coordinates.
    pub fn point_to_source(&self, x: f64, y: f64) -> (f64, f64) {
        if self.is_identity() {
            (x, y)
        } else {
            (x * self.scale_x, y * self.scale_y)
        }
    }

    /// Maps a point `(x, y)` in source frame coordinates to normalized baseline coordinates.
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

fn choose_interpolation(src_w: i32, src_h: i32, dst_w: i32, dst_h: i32) -> i32 {
    if dst_w < src_w || dst_h < src_h {
        imgproc::INTER_AREA
    } else {
        imgproc::INTER_LINEAR
    }
}

/// Resizes an RGBA `Frame` to `target_w x target_h` using OpenCV (`INTER_AREA` for downscaling,
/// `INTER_LINEAR` for upscaling). Identity size returns a clone without resampling.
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

/// Resizes a BGR `TemplateData` to `target_w x target_h` using OpenCV (`INTER_AREA` when
/// downscaling, `INTER_LINEAR` when upscaling). Identity size returns a clone with no resampling.
pub fn scale_template(
    templ: &TemplateData,
    target_w: i32,
    target_h: i32,
) -> Result<TemplateData, MaaError> {
    if templ.width <= 0
        || templ.height <= 0
        || templ.bgr.len() != (templ.width * templ.height * 3) as usize
    {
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

    Ok(TemplateData {
        name: templ.name.clone(),
        width: target_w,
        height: target_h,
        bgr: out_bgr,
    })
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

#[allow(dead_code)]
fn _assert_core_imported() {
    let _ = core::CV_8UC3;
}
