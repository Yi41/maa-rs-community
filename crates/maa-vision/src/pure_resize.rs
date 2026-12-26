//! Pure-Rust zero-OpenCV image resizing (`INTER_AREA` downscale and `INTER_LINEAR` upscale)
//! for `CV_8UC4` RGBA frames and `CV_8UC3` BGR templates.
//!
//! Uses separable two-pass horizontal + vertical resampling matching OpenCV's pixel-center
//! coordinate convention (`(x + 0.5) * scale - 0.5` for `INTER_LINEAR`, exact box-overlap
//! area integration for `INTER_AREA`) so `resolution.rs` can retire its OpenCV dependency
//! once oracle parity is verified in CI.

use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;

use crate::template::TemplateData;

/// Resampling filter mode matching OpenCV `imgproc::INTER_AREA` / `imgproc::INTER_LINEAR`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeInterp {
    Area,
    Linear,
}

/// Choose `Area` when downscaling along either axis, `Linear` otherwise (matching `resolution.rs`).
#[inline]
pub fn choose_resize_interp(
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
) -> ResizeInterp {
    if dst_w < src_w || dst_h < src_h {
        ResizeInterp::Area
    } else {
        ResizeInterp::Linear
    }
}

struct Tap1D {
    start: usize,
    weights: Vec<f32>,
}

fn build_linear_taps(src_len: usize, dst_len: usize) -> Vec<Tap1D> {
    let scale = (src_len as f64) / (dst_len as f64);
    let max_idx = (src_len - 1) as isize;
    (0..dst_len)
        .map(|d| {
            let fx = (d as f64 + 0.5) * scale - 0.5;
            let x0 = fx.floor() as isize;
            let alpha = (fx - x0 as f64) as f32;
            let i0 = x0.clamp(0, max_idx) as usize;
            let i1 = (x0 + 1).clamp(0, max_idx) as usize;
            if i0 == i1 {
                Tap1D {
                    start: i0,
                    weights: vec![1.0],
                }
            } else {
                Tap1D {
                    start: i0,
                    weights: vec![1.0 - alpha, alpha],
                }
            }
        })
        .collect()
}

fn build_area_taps(src_len: usize, dst_len: usize) -> Vec<Tap1D> {
    if dst_len >= src_len {
        return build_linear_taps(src_len, dst_len);
    }
    let scale = (src_len as f64) / (dst_len as f64);
    (0..dst_len)
        .map(|d| {
            let left = (d as f64) * scale;
            let right = ((d + 1) as f64) * scale;
            let start = (left.floor() as usize).min(src_len - 1);
            let end = (right.ceil() as usize).min(src_len);
            let span = (right - left).max(1e-12);
            let mut weights = Vec::with_capacity(end.saturating_sub(start).max(1));
            for s in start..end {
                let ov_l = left.max(s as f64);
                let ov_r = right.min((s + 1) as f64);
                let w = ((ov_r - ov_l).max(0.0) / span) as f32;
                weights.push(w);
            }
            if weights.is_empty() {
                weights.push(1.0);
            }
            Tap1D { start, weights }
        })
        .collect()
}

fn resize_separable<const C: usize>(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    interp: ResizeInterp,
) -> Vec<u8> {
    let Some(expected_src) = src_w.checked_mul(src_h).and_then(|n| n.checked_mul(C)) else {
        return Vec::new();
    };
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 || src.len() != expected_src {
        return Vec::new();
    }
    if src_w == dst_w && src_h == dst_h {
        return src.to_vec();
    }

    let x_taps = match interp {
        ResizeInterp::Area => build_area_taps(src_w, dst_w),
        ResizeInterp::Linear => build_linear_taps(src_w, dst_w),
    };
    let y_taps = match interp {
        ResizeInterp::Area => build_area_taps(src_h, dst_h),
        ResizeInterp::Linear => build_linear_taps(src_h, dst_h),
    };

    // Pass 1: Horizontal resample (src_w x src_h -> dst_w x src_h in f32).
    let mut horiz = vec![0.0f32; dst_w * src_h * C];
    for y in 0..src_h {
        let src_row = y * src_w * C;
        let dst_row = y * dst_w * C;
        for (dx, tap) in x_taps.iter().enumerate() {
            let mut acc = [0.0f32; C];
            for (k, &w) in tap.weights.iter().enumerate() {
                let p = src_row + (tap.start + k) * C;
                for c in 0..C {
                    acc[c] += (src[p + c] as f32) * w;
                }
            }
            let out_p = dst_row + dx * C;
            horiz[out_p..out_p + C].copy_from_slice(&acc);
        }
    }

    // Pass 2: Vertical resample (dst_w x src_h -> dst_w x dst_h in u8).
    let mut out = vec![0u8; dst_w * dst_h * C];
    let row_elems = dst_w * C;
    for (dy, tap) in y_taps.iter().enumerate() {
        let dst_row = dy * row_elems;
        let mut line = vec![0.0f32; row_elems];
        for (k, &w) in tap.weights.iter().enumerate() {
            let h_row = (tap.start + k) * row_elems;
            let src_line = &horiz[h_row..h_row + row_elems];
            for (acc, &v) in line.iter_mut().zip(src_line) {
                *acc += v * w;
            }
        }
        for (dst_byte, &val) in out[dst_row..dst_row + row_elems].iter_mut().zip(&line) {
            *dst_byte = val.round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

/// Pure-Rust RGBA (`CV_8UC4`) resize.
pub fn resize_rgba(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    interp: ResizeInterp,
) -> Vec<u8> {
    resize_separable::<4>(src, src_w, src_h, dst_w, dst_h, interp)
}

/// Pure-Rust BGR/RGB (`CV_8UC3`) resize.
pub fn resize_bgr(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    interp: ResizeInterp,
) -> Vec<u8> {
    resize_separable::<3>(src, src_w, src_h, dst_w, dst_h, interp)
}

/// Pure-Rust equivalent of `resolution::resize_frame` (`INTER_AREA` downscale,
/// `INTER_LINEAR` upscale). Identity size returns a clone without resampling.
pub fn resize_frame_pure(frame: &Frame, target_w: u32, target_h: u32) -> Result<Frame, MaaError> {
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
            MaaCode::VisionError,
            format!("target resize dimensions must be positive, got {target_w}x{target_h}"),
        ));
    }
    if frame.width == target_w && frame.height == target_h {
        return Ok(frame.clone());
    }
    let interp = choose_resize_interp(
        frame.width as usize,
        frame.height as usize,
        target_w as usize,
        target_h as usize,
    );
    let rgba = resize_rgba(
        &frame.rgba,
        frame.width as usize,
        frame.height as usize,
        target_w as usize,
        target_h as usize,
        interp,
    );
    Ok(Frame::new(frame.id.clone(), target_w, target_h, rgba))
}

/// Pure-Rust equivalent of `resolution::scale_template` (`INTER_AREA` downscale,
/// `INTER_LINEAR` upscale). Identity size returns a clone without resampling.
pub fn resize_template_pure(
    templ: &TemplateData,
    target_w: i32,
    target_h: i32,
) -> Result<TemplateData, MaaError> {
    if !templ.has_valid_bgr_len() {
        return Err(MaaError::new(
            MaaCode::VisionError,
            format!(
                "invalid template {} data: {}x{} but {} bytes",
                templ.name,
                templ.width,
                templ.height,
                templ.bgr.len()
            ),
        ));
    }
    if target_w <= 0 || target_h <= 0 {
        return Err(MaaError::new(
            MaaCode::VisionError,
            format!("target template dimensions must be positive, got {target_w}x{target_h}"),
        ));
    }
    if templ.width == target_w && templ.height == target_h {
        return Ok(templ.clone());
    }
    let interp = choose_resize_interp(
        templ.width as usize,
        templ.height as usize,
        target_w as usize,
        target_h as usize,
    );
    let bgr = resize_bgr(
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
        bgr,
    ))
}

#[cfg(test)]
mod pure_tests {
    use super::*;

    #[test]
    fn resize_template_pure_rejects_corrupt_or_overflowing_bgr_length() {
        let truncated = TemplateData::from_bgr("bad.png", 16, 16, vec![0u8; 10]);
        assert!(resize_template_pure(&truncated, 8, 8).is_err());
        assert!(resize_template_pure(&truncated, 16, 16).is_err());

        let overflow = TemplateData::from_bgr("huge.png", 50_000, 50_000, Vec::new());
        assert!(resize_template_pure(&overflow, 8, 8).is_err());
    }
}

#[cfg(all(test, feature = "opencv-oracle"))]
mod opencv_parity_tests {
    use super::*;
    use crate::resolution::{
        resize_frame_opencv as resize_frame, scale_template_opencv as scale_template,
    };

    fn synthetic_rgba_frame(id: &str, w: u32, h: u32) -> Frame {
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let idx = (y * w as usize + x) * 4;
                rgba[idx] = ((x * 5 + y * 3) % 251) as u8;
                rgba[idx + 1] = ((x * 2 + y * 7 + 40) % 251) as u8;
                rgba[idx + 2] = ((x * 11 + y * 13 + 90) % 251) as u8;
                rgba[idx + 3] = 255;
            }
        }
        Frame::new(id, w, h, rgba)
    }

    #[test]
    fn pure_resize_downscale_1080p_to_720p_matches_opencv_inter_area() {
        let src = synthetic_rgba_frame("1080p", 192, 108);
        let cv = resize_frame(&src, 128, 72).unwrap();
        let pure = resize_frame_pure(&src, 128, 72).unwrap();
        assert_eq!(pure.width, cv.width);
        assert_eq!(pure.height, cv.height);

        let mut max_diff = 0i32;
        let mut sum_diff = 0u64;
        for (&a, &b) in pure.rgba.iter().zip(cv.rgba.iter()) {
            let d = (a as i32 - b as i32).abs();
            max_diff = max_diff.max(d);
            sum_diff += d as u64;
        }
        let mae = (sum_diff as f64) / (pure.rgba.len() as f64);
        assert!(
            max_diff <= 2 && mae <= 0.5,
            "INTER_AREA 1.5x parity drift: max_diff={max_diff}, mae={mae:.4}"
        );
    }

    #[test]
    fn pure_resize_upscale_matches_opencv_inter_linear() {
        let src = synthetic_rgba_frame("360p", 64, 36);
        let cv = resize_frame(&src, 128, 72).unwrap();
        let pure = resize_frame_pure(&src, 128, 72).unwrap();
        assert_eq!(pure.width, cv.width);
        assert_eq!(pure.height, cv.height);

        let mut max_diff = 0i32;
        for (&a, &b) in pure.rgba.iter().zip(cv.rgba.iter()) {
            let d = (a as i32 - b as i32).abs();
            max_diff = max_diff.max(d);
        }
        assert!(
            max_diff <= 2,
            "INTER_LINEAR 2x parity drift: max_diff={max_diff}"
        );
    }

    #[test]
    fn pure_resize_template_bgr_matches_opencv_scale_template() {
        let w = 48usize;
        let h = 32usize;
        let mut rgb = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 3;
                rgb[i] = ((x * 7 + y * 5) % 255) as u8;
                rgb[i + 1] = ((x * 3 + y * 11) % 255) as u8;
                rgb[i + 2] = ((x * 13 + y * 2) % 255) as u8;
            }
        }
        let tpl = TemplateData::from_rgb("tpl.png", w as u32, h as u32, &rgb);
        // Downscale
        let cv_dn = scale_template(&tpl, 32, 21).unwrap();
        let pure_dn = resize_template_pure(&tpl, 32, 21).unwrap();
        let max_dn = pure_dn
            .bgr
            .iter()
            .zip(cv_dn.bgr.iter())
            .map(|(&a, &b)| (a as i32 - b as i32).abs())
            .max()
            .unwrap_or(0);
        assert!(max_dn <= 2, "template downscale max_diff={max_dn}");

        // Upscale
        let cv_up = scale_template(&tpl, 72, 48).unwrap();
        let pure_up = resize_template_pure(&tpl, 72, 48).unwrap();
        let max_up = pure_up
            .bgr
            .iter()
            .zip(cv_up.bgr.iter())
            .map(|(&a, &b)| (a as i32 - b as i32).abs())
            .max()
            .unwrap_or(0);
        assert!(max_up <= 2, "template upscale max_diff={max_up}");

        // Identity fast-path
        let id = resize_template_pure(&tpl, w as i32, h as i32).unwrap();
        assert_eq!(id.bgr, tpl.bgr);
    }
}
