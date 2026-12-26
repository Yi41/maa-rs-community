//! Pure-Rust zero-OpenCV color-space conversion (`BGR/RGB -> Gray`, `BGR/RGB -> HSV`),
//! `ColorRange` binary masking with 3x3 `MORPH_CLOSE` (`BORDER_REPLICATE`), and sparse
//! binary F1 correlation for MAA `HSVCount` / `RGBCount` matching.
//!
//! All integer fixed-point tables match OpenCV 4.x `CV_8U` `COLOR_BGR2GRAY`,
//! `COLOR_BGR2HSV` (`H in [0..=179], S/V in [0..=255]`), and `morphologyEx(MORPH_CLOSE)`
//! semantics so `maa-vision` can progressively retire its mandatory OpenCV C++ dependency
//! while preserving oracle parity.

use std::sync::OnceLock;

use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;

use crate::template::{ColorRange, MatchMethod, TemplateData, TemplateMatch, TemplateMatchOptions};

const HSV_SHIFT: i32 = 12;
const HSV_HALF: i32 = 1 << (HSV_SHIFT - 1);

struct HsvTables {
    sdiv: [i32; 256],
    hdiv: [i32; 256],
}

fn hsv_tables() -> &'static HsvTables {
    static TABLES: OnceLock<HsvTables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut sdiv = [0i32; 256];
        let mut hdiv = [0i32; 256];
        for i in 1..256 {
            sdiv[i] = (((255 << HSV_SHIFT) as f64) / (i as f64)).round() as i32;
            hdiv[i] = (((180 << HSV_SHIFT) as f64) / (6.0 * (i as f64))).round() as i32;
        }
        HsvTables { sdiv, hdiv }
    })
}

/// Exact OpenCV `CV_8U` `COLOR_BGR2GRAY` fixed-point formula (BT.601 14-bit weights:
/// `0.299 * R + 0.587 * G + 0.114 * B`).
#[inline]
pub fn bgr_to_gray_pixel(b: u8, g: u8, r: u8) -> u8 {
    (((r as u32) * 4899 + (g as u32) * 9617 + (b as u32) * 1868 + 8192) >> 14) as u8
}

/// Exact OpenCV `CV_8U` `COLOR_BGR2HSV` (`H in [0..=179]`, `S in [0..=255]`, `V in [0..=255]`).
#[inline]
pub fn bgr_to_hsv_pixel(b: u8, g: u8, r: u8) -> [u8; 3] {
    let tables = hsv_tables();
    let bi = b as i32;
    let gi = g as i32;
    let ri = r as i32;

    let v = bi.max(gi).max(ri);
    let min_c = bi.min(gi).min(ri);
    let diff = v - min_c;

    let s = if v == 0 {
        0
    } else {
        ((diff * tables.sdiv[v as usize] + HSV_HALF) >> HSV_SHIFT).clamp(0, 255) as u8
    };

    let h = if diff == 0 {
        0u8
    } else {
        let h_raw = if v == ri {
            (gi - bi) * tables.hdiv[diff as usize]
        } else if v == gi {
            (bi - ri) * tables.hdiv[diff as usize] + (60 << HSV_SHIFT)
        } else {
            (ri - gi) * tables.hdiv[diff as usize] + (120 << HSV_SHIFT)
        };
        let mut h_deg = (h_raw + HSV_HALF) >> HSV_SHIFT;
        if h_deg < 0 {
            h_deg += 180;
        } else if h_deg >= 180 {
            h_deg -= 180;
        }
        h_deg.clamp(0, 179) as u8
    };

    [h, s, v as u8]
}

/// Convert a tight `CV_8UC3` BGR buffer into a `CV_8UC1` grayscale buffer.
pub fn bgr_to_gray_plane(bgr: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bgr.len() / 3);
    for px in bgr.as_chunks::<3>().0 {
        out.push(bgr_to_gray_pixel(px[0], px[1], px[2]));
    }
    out
}

/// Convert a tight `CV_8UC3` BGR buffer into a `CV_8UC3` OpenCV-range HSV buffer.
pub fn bgr_to_hsv_plane(bgr: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bgr.len());
    for px in bgr.as_chunks::<3>().0 {
        let hsv = bgr_to_hsv_pixel(px[0], px[1], px[2]);
        out.extend_from_slice(&hsv);
    }
    out
}

/// Convert a tight `CV_8UC3` RGB buffer into a `CV_8UC1` grayscale buffer.
pub fn rgb_to_gray_plane(rgb: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgb.len() / 3);
    for px in rgb.as_chunks::<3>().0 {
        out.push(bgr_to_gray_pixel(px[2], px[1], px[0]));
    }
    out
}

/// Convert a tight `CV_8UC3` RGB buffer into a `CV_8UC3` OpenCV-range HSV buffer.
pub fn rgb_to_hsv_plane(rgb: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgb.len());
    for px in rgb.as_chunks::<3>().0 {
        let hsv = bgr_to_hsv_pixel(px[2], px[1], px[0]);
        out.extend_from_slice(&hsv);
    }
    out
}

/// 3x3 rectangular `MORPH_CLOSE` (`dilate` then `erode`) with `BORDER_REPLICATE`,
/// bit-for-bit equivalent to OpenCV `morphologyEx(MORPH_CLOSE, 3x3 MORPH_RECT, BORDER_REPLICATE)`
/// on `CV_8UC1` masks.
pub fn morph_close_3x3_replicate(mask: &[u8], width: usize, height: usize) -> Vec<u8> {
    let Some(total) = width.checked_mul(height) else {
        return Vec::new();
    };
    if total == 0 || mask.len() != total {
        return Vec::new();
    }
    let mut dilated = vec![0u8; width * height];
    for y in 0..height {
        let y0 = y.saturating_sub(1);
        let y1 = y;
        let y2 = (y + 1).min(height - 1);
        let row_out = y * width;
        for x in 0..width {
            let x0 = x.saturating_sub(1);
            let x1 = x;
            let x2 = (x + 1).min(width - 1);
            let mut m = 0u8;
            for &ry in &[y0, y1, y2] {
                let base = ry * width;
                m = m.max(mask[base + x0]);
                m = m.max(mask[base + x1]);
                m = m.max(mask[base + x2]);
            }
            dilated[row_out + x] = m;
        }
    }

    let mut closed = vec![0u8; width * height];
    for y in 0..height {
        let y0 = y.saturating_sub(1);
        let y1 = y;
        let y2 = (y + 1).min(height - 1);
        let row_out = y * width;
        for x in 0..width {
            let x0 = x.saturating_sub(1);
            let x1 = x;
            let x2 = (x + 1).min(width - 1);
            let mut m = 255u8;
            for &ry in &[y0, y1, y2] {
                let base = ry * width;
                m = m.min(dilated[base + x0]);
                m = m.min(dilated[base + x1]);
                m = m.min(dilated[base + x2]);
            }
            closed[row_out + x] = m;
        }
    }
    closed
}

/// Pure-Rust equivalent of `template::calc_mask`: evaluates `ColorRange::Gray` and
/// `ColorRange::Color` with inclusive `[lower..=upper]` bounds, bitwise-ORs across
/// ranges (`0` or `255`), and optionally applies 3x3 `MORPH_CLOSE` (`BORDER_REPLICATE`).
pub fn calc_color_mask(
    width: usize,
    height: usize,
    color_pixels: &[u8],
    gray_pixels: &[u8],
    ranges: &[ColorRange],
    with_close: bool,
) -> Vec<u8> {
    let Some(n) = width.checked_mul(height) else {
        return Vec::new();
    };
    let Some(color_len) = n.checked_mul(3) else {
        return Vec::new();
    };
    if n == 0 || color_pixels.len() < color_len || gray_pixels.len() < n {
        return Vec::new();
    }
    let mut mask = vec![0u8; n];
    for range in ranges {
        match *range {
            ColorRange::Gray { lower, upper } => {
                for i in 0..n {
                    let v = i32::from(gray_pixels[i]);
                    if v >= lower && v <= upper {
                        mask[i] = 255;
                    }
                }
            }
            ColorRange::Color { lower, upper } => {
                for (m, px) in mask.iter_mut().zip(color_pixels.as_chunks::<3>().0) {
                    let c0 = i32::from(px[0]);
                    let c1 = i32::from(px[1]);
                    let c2 = i32::from(px[2]);
                    if c0 >= lower[0]
                        && c0 <= upper[0]
                        && c1 >= lower[1]
                        && c1 <= upper[1]
                        && c2 >= lower[2]
                        && c2 <= upper[2]
                    {
                        *m = 255;
                    }
                }
            }
        }
    }
    if with_close {
        morph_close_3x3_replicate(&mask, width, height)
    } else {
        mask
    }
}

/// Computes the per-position binary F1 map `2 * TP / (sum_active(image) + TP_FN(template))`
/// for `HSVCount` / `RGBCount` matching using an O(1)-per-window 2D integral image for
/// `sum_active` and sparse active-pixel correlation for `TP`.
///
/// Both `image_mask` and `templ_mask` treat any non-zero byte (`> 1`, matching OpenCV
/// `THRESH_BINARY(1.0, 1.0)` on `0/255` masks) as active (`1`).
pub fn score_binary_color_f1_map(
    image_mask: &[u8],
    iw: usize,
    ih: usize,
    templ_mask: &[u8],
    tw: usize,
    th: usize,
) -> (Vec<f32>, usize, usize) {
    if iw < tw || ih < th || tw == 0 || th == 0 {
        return (Vec::new(), 0, 0);
    }
    let (Some(img_len), Some(tpl_len)) = (iw.checked_mul(ih), tw.checked_mul(th)) else {
        return (Vec::new(), 0, 0);
    };
    if image_mask.len() < img_len || templ_mask.len() < tpl_len {
        return (Vec::new(), 0, 0);
    }
    let out_w = iw - tw + 1;
    let out_h = ih - th + 1;
    let ops = out_w.saturating_mul(out_h).saturating_mul(tpl_len);
    if ops >= crate::fft2d::FFT_CROSSOVER_OPS {
        let mut tpl_bin = vec![0.0f64; tpl_len];
        let mut tp_fn = 0.0f64;
        for (i, &v) in templ_mask[..tpl_len].iter().enumerate() {
            if v > 1 {
                tpl_bin[i] = 1.0;
                tp_fn += 1.0;
            }
        }
        let mut img_bin = vec![0.0f64; img_len];
        let stride = iw + 1;
        let mut integral = vec![0u32; (ih + 1) * stride];
        for y in 0..ih {
            let mut row_sum = 0u32;
            for x in 0..iw {
                let b = u32::from(image_mask[y * iw + x] > 1);
                if b != 0 {
                    img_bin[y * iw + x] = 1.0;
                }
                row_sum += b;
                integral[(y + 1) * stride + (x + 1)] = integral[y * stride + (x + 1)] + row_sum;
            }
        }
        let mut tp_map = vec![0.0f64; out_w * out_h];
        if tp_fn > 0.0 {
            crate::fft2d::accumulate_ccorr_2d_fft(&img_bin, iw, ih, &tpl_bin, tw, th, &mut tp_map);
        }
        let mut f1_map = vec![0.0f32; out_w * out_h];
        for y in 0..out_h {
            let y2 = y + th;
            for x in 0..out_w {
                let x2 = x + tw;
                let sum_active = (integral[y2 * stride + x2] + integral[y * stride + x]
                    - integral[y * stride + x2]
                    - integral[y2 * stride + x]) as f64;
                let denom = sum_active + tp_fn;
                if denom > 0.0 {
                    let tp = tp_map[y * out_w + x].max(0.0);
                    f1_map[y * out_w + x] = (2.0 * tp / denom) as f32;
                }
            }
        }
        return (f1_map, out_w, out_h);
    }

    // 1. Collect sparse active coordinates in template (> 1 matches THRESH_BINARY(1.0, 1.0)).
    let mut active_coords: Vec<(usize, usize)> = Vec::new();
    for ty in 0..th {
        let row = ty * tw;
        for tx in 0..tw {
            if templ_mask[row + tx] > 1 {
                active_coords.push((tx, ty));
            }
        }
    }
    let tp_fn = active_coords.len() as f32;

    // 2. Build 2D prefix sum (integral image) of binary image mask for O(1) window sums.
    let stride = iw + 1;
    let mut integral = vec![0u32; (ih + 1) * stride];
    for y in 0..ih {
        let mut row_sum = 0u32;
        let src_row = y * iw;
        let dst_row = (y + 1) * stride;
        let prev_row = y * stride;
        for x in 0..iw {
            if image_mask[src_row + x] > 1 {
                row_sum += 1;
            }
            integral[dst_row + x + 1] = integral[prev_row + x + 1] + row_sum;
        }
    }

    // 3. Evaluate F1 at every valid (ox, oy) window.
    let mut f1_map = vec![0.0f32; out_w * out_h];
    if active_coords.is_empty() {
        return (f1_map, out_w, out_h);
    }
    for oy in 0..out_h {
        let y0 = oy * stride;
        let y1 = (oy + th) * stride;
        let out_row = oy * out_w;
        for ox in 0..out_w {
            let sum_active = (integral[y1 + ox + tw] + integral[y0 + ox]
                - integral[y1 + ox]
                - integral[y0 + ox + tw]) as f32;
            let denom = sum_active + tp_fn;
            if denom <= 0.0 {
                continue;
            }
            let mut tp = 0u32;
            for &(tx, ty) in &active_coords {
                if image_mask[(oy + ty) * iw + (ox + tx)] > 1 {
                    tp += 1;
                }
            }
            f1_map[out_row + ox] = (2.0 * (tp as f32)) / denom;
        }
    }
    (f1_map, out_w, out_h)
}

/// Pure-Rust zero-OpenCV `HSVCount` / `RGBCount` matcher for `pure_color = true`
/// (where base ZNCC weight is `1.0` and score equals the binary color-mask F1).
pub fn match_pure_color_count(
    frame: &Frame,
    roi: Option<Rect>,
    templ: &TemplateData,
    threshold: f64,
    opts: &TemplateMatchOptions,
) -> Result<TemplateMatch, MaaError> {
    if opts.method == MatchMethod::Ccoeff {
        return Err(MaaError::new(
            MaaCode::VisionError,
            "match_pure_color_count requires HsvCount or RgbCount",
        ));
    }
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
    if !templ.has_valid_bgr_len() {
        return Err(MaaError::new(
            MaaCode::VisionError,
            format!("invalid template data: {}", templ.name),
        ));
    }

    let fw = frame.width as i32;
    let fh = frame.height as i32;
    let region = match roi {
        Some(r) => r.clamp_to(fw, fh).ok_or_else(|| {
            MaaError::new(
                MaaCode::InvalidParams,
                format!("roi {:?} does not intersect frame {}x{}", r, fw, fh),
            )
        })?,
        None => Rect::full(fw, fh),
    };

    let base = TemplateMatch {
        template: templ.name.clone(),
        method: "MatchTemplate".to_string(),
        score: 0.0,
        threshold,
        matched: false,
        rect: None,
        note: None,
    };
    if region.w < templ.width || region.h < templ.height {
        return Ok(TemplateMatch {
            note: Some(format!(
                "roi {}x{} is smaller than template {}x{}",
                region.w, region.h, templ.width, templ.height
            )),
            ..base
        });
    }

    let rw = region.w as usize;
    let rh = region.h as usize;
    let tw = templ.width as usize;
    let th = templ.height as usize;

    // Extract tight ROI BGR + RGB from frame.rgba in a single pass.
    let mut img_rgb = Vec::with_capacity(rw * rh * 3);
    let mut img_gray = Vec::with_capacity(rw * rh);
    let frame_w = frame.width as usize;
    for dy in 0..rh {
        let row_start = ((region.y as usize + dy) * frame_w + region.x as usize) * 4;
        let row_slice = &frame.rgba[row_start..row_start + rw * 4];
        for px in row_slice.as_chunks::<4>().0 {
            img_rgb.push(px[0]);
            img_rgb.push(px[1]);
            img_rgb.push(px[2]);
            img_gray.push(bgr_to_gray_pixel(px[2], px[1], px[0]));
        }
    }

    let tpl_gray = bgr_to_gray_plane(&templ.bgr);
    let (img_color, tpl_color) = match opts.method {
        MatchMethod::HsvCount => (rgb_to_hsv_plane(&img_rgb), bgr_to_hsv_plane(&templ.bgr)),
        MatchMethod::RgbCount => {
            let mut tpl_rgb = Vec::with_capacity(templ.bgr.len());
            for px in templ.bgr.as_chunks::<3>().0 {
                tpl_rgb.push(px[2]);
                tpl_rgb.push(px[1]);
                tpl_rgb.push(px[0]);
            }
            (img_rgb, tpl_rgb)
        }
        MatchMethod::Ccoeff => unreachable!(),
    };

    let templ_mask = calc_color_mask(
        tw,
        th,
        &tpl_color,
        &tpl_gray,
        &opts.color_scales,
        opts.color_with_close,
    );
    let image_mask = calc_color_mask(
        rw,
        rh,
        &img_color,
        &img_gray,
        &opts.color_scales,
        opts.color_with_close,
    );

    let (f1_map, out_w, _out_h) =
        score_binary_color_f1_map(&image_mask, rw, rh, &templ_mask, tw, th);

    let mut max_val = f64::NEG_INFINITY;
    let mut best_x = 0i32;
    let mut best_y = 0i32;
    if out_w > 0 {
        for (i, &raw) in f1_map.iter().enumerate() {
            let v = raw as f64;
            if v.is_finite() && (0.0..=1.0 + 1e-5).contains(&v) && v > max_val {
                max_val = v;
                best_x = (i % out_w) as i32;
                best_y = (i / out_w) as i32;
            }
        }
    }
    let score = if max_val.is_finite() { max_val } else { 0.0 };

    Ok(TemplateMatch {
        score,
        matched: score >= threshold,
        rect: Some(Rect::new(
            region.x + best_x,
            region.y + best_y,
            templ.width,
            templ.height,
        )),
        ..base
    })
}

/// Computes the full 2D `TM_CCOEFF_NORMED` correlation map over an RGB ROI (`iw x ih`)
/// and RGB template (`tw x th`), optionally restricted to active pixels where `mask[i] > 0`.
///
/// Matches OpenCV 4.x `matchTemplate(TM_CCOEFF_NORMED, mask)` semantics on `CV_8UC3` inputs
/// with `CV_8UC1` binary masks.
pub fn zncc_score_map_masked_rgb(
    img_rgb: &[u8],
    iw: usize,
    ih: usize,
    tpl_rgb: &[u8],
    tw: usize,
    th: usize,
    mask: Option<&[u8]>,
) -> (Vec<f32>, usize, usize) {
    if iw < tw || ih < th || tw == 0 || th == 0 {
        return (Vec::new(), 0, 0);
    }
    let (Some(img_px), Some(total)) = (iw.checked_mul(ih), tw.checked_mul(th)) else {
        return (Vec::new(), 0, 0);
    };
    let (Some(img_bytes), Some(tpl_bytes)) = (img_px.checked_mul(3), total.checked_mul(3)) else {
        return (Vec::new(), 0, 0);
    };
    if img_rgb.len() < img_bytes
        || tpl_rgb.len() < tpl_bytes
        || mask.is_some_and(|m| m.len() < total)
    {
        return (Vec::new(), 0, 0);
    }
    let out_w = iw - tw + 1;
    let out_h = ih - th + 1;
    let ops = out_w.saturating_mul(out_h).saturating_mul(total);
    if ops >= crate::fft2d::FFT_CROSSOVER_OPS {
        let mut mask_f = vec![1.0f64; total];
        let mut active_count = 0usize;
        let mut sum_t = [0.0f64; 3];
        for i in 0..total {
            if mask.is_none_or(|m| m[i] != 0) {
                active_count += 1;
                sum_t[0] += f64::from(tpl_rgb[i * 3]);
                sum_t[1] += f64::from(tpl_rgb[i * 3 + 1]);
                sum_t[2] += f64::from(tpl_rgb[i * 3 + 2]);
            } else {
                mask_f[i] = 0.0;
            }
        }
        if active_count == 0 {
            return (vec![0.0f32; out_w * out_h], out_w, out_h);
        }
        let n = active_count as f64;
        let mean_t = [sum_t[0] / n, sum_t[1] / n, sum_t[2] / n];
        let mut t_energy = 0.0f64;
        let mut t_zero_planes = [
            vec![0.0f64; total],
            vec![0.0f64; total],
            vec![0.0f64; total],
        ];
        for i in 0..total {
            if mask_f[i] != 0.0 {
                for c in 0..3 {
                    let d = f64::from(tpl_rgb[i * 3 + c]) - mean_t[c];
                    t_zero_planes[c][i] = d;
                    t_energy += d * d;
                }
            }
        }
        if t_energy <= 1e-12 {
            return (vec![0.0f32; out_w * out_h], out_w, out_h);
        }

        let mut dot_map = vec![0.0f64; out_w * out_h];
        let mut img_var_map = vec![0.0f64; out_w * out_h];
        let mut img_planes = [
            vec![0.0f64; iw * ih],
            vec![0.0f64; iw * ih],
            vec![0.0f64; iw * ih],
        ];
        for i in 0..(iw * ih) {
            let base = i * 3;
            img_planes[0][i] = f64::from(img_rgb[base]);
            img_planes[1][i] = f64::from(img_rgb[base + 1]);
            img_planes[2][i] = f64::from(img_rgb[base + 2]);
        }
        crate::fft2d::accumulate_ccorr_2d_fft_rgb(
            [&img_planes[0], &img_planes[1], &img_planes[2]],
            iw,
            ih,
            [&t_zero_planes[0], &t_zero_planes[1], &t_zero_planes[2]],
            tw,
            th,
            &mut dot_map,
        );

        let is_masked = active_count < total;
        let mask_kernel =
            is_masked.then(|| crate::fft2d::Fft2dKernel::prepare(iw, ih, &mask_f, tw, th));
        let mut img_sq_plane = if is_masked {
            vec![0.0f64; iw * ih]
        } else {
            Vec::new()
        };
        let stride = iw + 1;
        let mut sum_int = if !is_masked {
            vec![0.0f64; (ih + 1) * stride]
        } else {
            Vec::new()
        };
        let mut sq_int = if !is_masked {
            vec![0.0f64; (ih + 1) * stride]
        } else {
            Vec::new()
        };

        for img_plane in &img_planes {
            if let Some(ref mk) = mask_kernel {
                for (dst, &v) in img_sq_plane.iter_mut().zip(img_plane.iter()) {
                    *dst = v * v;
                }
                let mut sum_im = vec![0.0f64; out_w * out_h];
                let mut sum_i2m = vec![0.0f64; out_w * out_h];
                mk.accumulate_ccorr(img_plane, iw, ih, &mut sum_im);
                mk.accumulate_ccorr(&img_sq_plane, iw, ih, &mut sum_i2m);
                for idx in 0..(out_w * out_h) {
                    let s = sum_im[idx];
                    let sq = sum_i2m[idx];
                    let var = (sq - (s * s) / n).max(0.0);
                    let eps = 1e-12_f64.max(sq.abs() * 1e-10);
                    if var > eps {
                        img_var_map[idx] += var;
                    }
                }
            } else {
                sum_int.fill(0.0);
                sq_int.fill(0.0);
                for y in 0..ih {
                    let mut rs = 0.0f64;
                    let mut rsq = 0.0f64;
                    for x in 0..iw {
                        let v = img_plane[y * iw + x];
                        rs += v;
                        rsq += v * v;
                        sum_int[(y + 1) * stride + (x + 1)] = sum_int[y * stride + (x + 1)] + rs;
                        sq_int[(y + 1) * stride + (x + 1)] = sq_int[y * stride + (x + 1)] + rsq;
                    }
                }
                for y in 0..out_h {
                    let y2 = y + th;
                    let row_off = y * out_w;
                    for x in 0..out_w {
                        let x2 = x + tw;
                        let s = sum_int[y2 * stride + x2] + sum_int[y * stride + x]
                            - sum_int[y * stride + x2]
                            - sum_int[y2 * stride + x];
                        let sq = sq_int[y2 * stride + x2] + sq_int[y * stride + x]
                            - sq_int[y * stride + x2]
                            - sq_int[y2 * stride + x];
                        let var = (sq - (s * s) / n).max(0.0);
                        let eps = 1e-12_f64.max(sq.abs() * 1e-10);
                        if var > eps {
                            img_var_map[row_off + x] += var;
                        }
                    }
                }
            }
        }

        let mut scores = vec![0.0f32; out_w * out_h];
        for idx in 0..(out_w * out_h) {
            let denom = (t_energy * img_var_map[idx]).sqrt();
            if denom > 1e-12 && denom.is_finite() {
                scores[idx] = (dot_map[idx] / denom).clamp(-1.0, 1.0) as f32;
            }
        }
        return (scores, out_w, out_h);
    }

    // 1. Gather active template pixel coordinates and channel means.
    let mut active_idx: Vec<(usize, usize, f64, f64, f64)> = Vec::new();
    let mut sum_t = [0.0f64; 3];
    for ty in 0..th {
        let row = ty * tw;
        for tx in 0..tw {
            let idx = row + tx;
            if let Some(m) = mask {
                if m[idx] == 0 {
                    continue;
                }
            }
            let base = idx * 3;
            let t0 = f64::from(tpl_rgb[base]);
            let t1 = f64::from(tpl_rgb[base + 1]);
            let t2 = f64::from(tpl_rgb[base + 2]);
            sum_t[0] += t0;
            sum_t[1] += t1;
            sum_t[2] += t2;
            active_idx.push((tx, ty, t0, t1, t2));
        }
    }
    let k = active_idx.len();
    if k == 0 {
        return (vec![0.0f32; out_w * out_h], out_w, out_h);
    }
    let k_f = k as f64;
    let mean_t = [sum_t[0] / k_f, sum_t[1] / k_f, sum_t[2] / k_f];

    // Pre-center active template samples: (tx, ty, t0', t1', t2') and compute template energy.
    let mut energy_t = 0.0f64;
    let mut active_centered: Vec<(usize, usize, f64, f64, f64)> = Vec::with_capacity(k);
    for (tx, ty, t0, t1, t2) in active_idx {
        let c0 = t0 - mean_t[0];
        let c1 = t1 - mean_t[1];
        let c2 = t2 - mean_t[2];
        energy_t += c0 * c0 + c1 * c1 + c2 * c2;
        active_centered.push((tx, ty, c0, c1, c2));
    }
    if energy_t <= 1e-12 {
        return (vec![0.0f32; out_w * out_h], out_w, out_h);
    }
    let _ = total;

    // 2. Evaluate masked ZNCC at every (ox, oy) window.
    let mut scores = vec![0.0f32; out_w * out_h];
    for oy in 0..out_h {
        let out_row = oy * out_w;
        for ox in 0..out_w {
            let mut sum_i = [0.0f64; 3];
            let mut sum_i2 = [0.0f64; 3];
            let mut num = 0.0f64;
            for &(tx, ty, tc0, tc1, tc2) in &active_centered {
                let p = ((oy + ty) * iw + (ox + tx)) * 3;
                let i0 = f64::from(img_rgb[p]);
                let i1 = f64::from(img_rgb[p + 1]);
                let i2 = f64::from(img_rgb[p + 2]);
                sum_i[0] += i0;
                sum_i[1] += i1;
                sum_i[2] += i2;
                sum_i2[0] += i0 * i0;
                sum_i2[1] += i1 * i1;
                sum_i2[2] += i2 * i2;
                num += i0 * tc0 + i1 * tc1 + i2 * tc2;
            }
            let energy_i = (sum_i2[0] - (sum_i[0] * sum_i[0]) / k_f).max(0.0)
                + (sum_i2[1] - (sum_i[1] * sum_i[1]) / k_f).max(0.0)
                + (sum_i2[2] - (sum_i[2] * sum_i[2]) / k_f).max(0.0);
            let denom = (energy_i * energy_t).sqrt();
            if denom > 1e-12 && denom.is_finite() {
                let s = (num / denom).clamp(-1.0, 1.0) as f32;
                if s.is_finite() {
                    scores[out_row + ox] = s;
                }
            }
        }
    }
    (scores, out_w, out_h)
}

/// Complete pure-Rust zero-OpenCV equivalent of `template::match_template_ex`, supporting
/// `Ccoeff`, `maskRange`, `HSVCount`, `RGBCount`, `colorScales`, `colorWithClose`, and
/// `pure_color`.
pub fn match_template_ex_pure(
    frame: &Frame,
    roi: Option<Rect>,
    templ: &TemplateData,
    threshold: f64,
    opts: &TemplateMatchOptions,
) -> Result<TemplateMatch, MaaError> {
    if opts.method != MatchMethod::Ccoeff && opts.pure_color {
        return match_pure_color_count(frame, roi, templ, threshold, opts);
    }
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
    if !templ.has_valid_bgr_len() {
        return Err(MaaError::new(
            MaaCode::VisionError,
            format!("invalid template data: {}", templ.name),
        ));
    }

    let fw = frame.width as i32;
    let fh = frame.height as i32;
    let region = match roi {
        Some(r) => r.clamp_to(fw, fh).ok_or_else(|| {
            MaaError::new(
                MaaCode::InvalidParams,
                format!("roi {:?} does not intersect frame {}x{}", r, fw, fh),
            )
        })?,
        None => Rect::full(fw, fh),
    };

    let base = TemplateMatch {
        template: templ.name.clone(),
        method: "MatchTemplate".to_string(),
        score: 0.0,
        threshold,
        matched: false,
        rect: None,
        note: None,
    };
    if region.w < templ.width || region.h < templ.height {
        return Ok(TemplateMatch {
            note: Some(format!(
                "roi {}x{} is smaller than template {}x{}",
                region.w, region.h, templ.width, templ.height
            )),
            ..base
        });
    }

    let rw = region.w as usize;
    let rh = region.h as usize;
    let tw = templ.width as usize;
    let th = templ.height as usize;

    let mut img_rgb = Vec::with_capacity(rw * rh * 3);
    let mut img_gray = Vec::with_capacity(rw * rh);
    let frame_w = frame.width as usize;
    for dy in 0..rh {
        let row_start = ((region.y as usize + dy) * frame_w + region.x as usize) * 4;
        let row_slice = &frame.rgba[row_start..row_start + rw * 4];
        for px in row_slice.as_chunks::<4>().0 {
            img_rgb.push(px[0]);
            img_rgb.push(px[1]);
            img_rgb.push(px[2]);
            img_gray.push(bgr_to_gray_pixel(px[2], px[1], px[0]));
        }
    }

    let mut tpl_rgb = Vec::with_capacity(templ.bgr.len());
    for px in templ.bgr.as_chunks::<3>().0 {
        tpl_rgb.push(px[2]);
        tpl_rgb.push(px[1]);
        tpl_rgb.push(px[0]);
    }
    let tpl_gray = bgr_to_gray_plane(&templ.bgr);

    let mask_opt = if let Some((lo, hi)) = opts.mask_range {
        let m = calc_color_mask(
            tw,
            th,
            &tpl_rgb,
            &tpl_gray,
            &[ColorRange::Gray {
                lower: lo,
                upper: hi,
            }],
            false,
        );
        let active = m.iter().filter(|&&v| v != 0).count();
        if active == 0 {
            return Ok(TemplateMatch {
                score: 0.0,
                matched: false,
                rect: Some(Rect::new(region.x, region.y, templ.width, templ.height)),
                ..base
            });
        }
        if active == m.len() {
            None
        } else {
            Some(m)
        }
    } else {
        None
    };

    let (zncc_vals, out_w, _out_h) =
        zncc_score_map_masked_rgb(&img_rgb, rw, rh, &tpl_rgb, tw, th, mask_opt.as_deref());

    let final_vals = if opts.method == MatchMethod::Ccoeff {
        zncc_vals
    } else {
        let (img_color, tpl_color) = match opts.method {
            MatchMethod::HsvCount => (rgb_to_hsv_plane(&img_rgb), bgr_to_hsv_plane(&templ.bgr)),
            MatchMethod::RgbCount => (img_rgb, tpl_rgb),
            MatchMethod::Ccoeff => unreachable!(),
        };
        let templ_mask = calc_color_mask(
            tw,
            th,
            &tpl_color,
            &tpl_gray,
            &opts.color_scales,
            opts.color_with_close,
        );
        let image_mask = calc_color_mask(
            rw,
            rh,
            &img_color,
            &img_gray,
            &opts.color_scales,
            opts.color_with_close,
        );
        let (f1_vals, f1_w, _f1_h) =
            score_binary_color_f1_map(&image_mask, rw, rh, &templ_mask, tw, th);
        if f1_w != out_w || f1_vals.len() != zncc_vals.len() {
            return Err(MaaError::new(
                MaaCode::VisionError,
                "pure count method result size mismatch",
            ));
        }
        if opts.pure_color {
            f1_vals
        } else {
            zncc_vals
                .iter()
                .zip(f1_vals.iter())
                .map(|(&z, &f1)| z * f1)
                .collect()
        }
    };

    let mut max_val = f64::NEG_INFINITY;
    let mut best_x = 0i32;
    let mut best_y = 0i32;
    if out_w > 0 {
        for (i, &raw) in final_vals.iter().enumerate() {
            let v = raw as f64;
            if v.is_finite() && (0.0..=1.0 + 1e-5).contains(&v) && v > max_val {
                max_val = v;
                best_x = (i % out_w) as i32;
                best_y = (i / out_w) as i32;
            }
        }
    }
    let score = if max_val.is_finite() { max_val } else { 0.0 };
    Ok(TemplateMatch {
        score,
        matched: score >= threshold,
        rect: Some(Rect::new(
            region.x + best_x,
            region.y + best_y,
            templ.width,
            templ.height,
        )),
        ..base
    })
}

#[cfg(test)]
mod pure_tests {
    use super::*;

    #[test]
    fn score_binary_color_f1_map_unifies_threshold_and_validates_lengths() {
        assert_eq!(
            score_binary_color_f1_map(&[255; 3], 4, 4, &[255; 4], 2, 2)
                .0
                .len(),
            0
        );
        assert_eq!(
            score_binary_color_f1_map(&[255; 16], 4, 4, &[255; 2], 2, 2)
                .0
                .len(),
            0
        );

        let (iw_s, ih_s, tw_s, th_s) = (8, 8, 4, 4);
        let (direct_scores, _, _) = score_binary_color_f1_map(
            &vec![1u8; iw_s * ih_s],
            iw_s,
            ih_s,
            &vec![1u8; tw_s * th_s],
            tw_s,
            th_s,
        );
        assert!(direct_scores.iter().all(|&v| v == 0.0));

        let (iw_l, ih_l, tw_l, th_l) = (64, 64, 16, 16);
        let (fft_scores, ow, oh) = score_binary_color_f1_map(
            &vec![1u8; iw_l * ih_l],
            iw_l,
            ih_l,
            &vec![1u8; tw_l * th_l],
            tw_l,
            th_l,
        );
        assert_eq!(ow * oh, fft_scores.len());
        assert!(fft_scores.iter().all(|&v| v == 0.0));
    }

    #[test]
    fn zncc_clamps_direct_path_and_suppresses_constant_window_fft_noise() {
        assert_eq!(
            zncc_score_map_masked_rgb(&[0; 3], 4, 4, &[0; 12], 2, 2, None)
                .0
                .len(),
            0
        );

        let (tw, th) = (4usize, 4usize);
        let mut tpl = Vec::with_capacity(tw * th * 3);
        for i in 0..(tw * th) {
            tpl.push(((i * 17) % 251) as u8);
            tpl.push(((i * 31 + 7) % 251) as u8);
            tpl.push(((i * 43 + 13) % 251) as u8);
        }
        let (direct, _, _) = zncc_score_map_masked_rgb(&tpl, tw, th, &tpl, tw, th, None);
        assert_eq!(direct.len(), 1);
        assert!((-1.0..=1.0).contains(&direct[0]), "score={}", direct[0]);

        let (iw, ih, ltw, lth) = (64usize, 64usize, 16usize, 16usize);
        let flat_img = vec![200u8; iw * ih * 3];
        let mut big_tpl = Vec::with_capacity(ltw * lth * 3);
        for i in 0..(ltw * lth) {
            big_tpl.push(((i * 19 + 5) % 251) as u8);
            big_tpl.push(((i * 29 + 11) % 251) as u8);
            big_tpl.push(((i * 37 + 17) % 251) as u8);
        }
        let mut partial_mask = vec![255u8; ltw * lth];
        partial_mask[0] = 0;
        let (scores_masked, _, _) =
            zncc_score_map_masked_rgb(&flat_img, iw, ih, &big_tpl, ltw, lth, Some(&partial_mask));
        assert!(
            scores_masked.iter().all(|&s| s == 0.0),
            "constant image window produced spurious masked FFT ZNCC score"
        );
        let (scores_unmasked, _, _) =
            zncc_score_map_masked_rgb(&flat_img, iw, ih, &big_tpl, ltw, lth, None);
        assert!(
            scores_unmasked.iter().all(|&s| s == 0.0),
            "constant image window produced spurious unmasked FFT ZNCC score"
        );
    }

    #[test]
    fn color_match_rejects_overflowing_template_dimensions() {
        let frame = Frame::new("f", 16, 16, vec![0u8; 16 * 16 * 4]);
        let bad = TemplateData::from_bgr("overflow", 50_000, 50_000, Vec::new());
        let opts = TemplateMatchOptions {
            method: MatchMethod::RgbCount,
            pure_color: true,
            ..Default::default()
        };
        assert!(match_pure_color_count(&frame, None, &bad, 0.8, &opts).is_err());
        assert!(
            match_template_ex_pure(&frame, None, &bad, 0.8, &TemplateMatchOptions::default())
                .is_err()
        );
    }
}

#[cfg(all(test, feature = "opencv-oracle"))]
mod tests {
    use super::*;
    use crate::template::match_template_ex_opencv as match_template_ex;
    use opencv::core::{self, Mat, Scalar, CV_8UC1, CV_8UC3};
    use opencv::imgproc;
    use opencv::prelude::*;

    #[test]
    fn pure_bgr_to_gray_and_hsv_match_opencv_cv_8u_exactly() {
        // Dense grid covering all 3 channels (0, 17, 51, 85, 119, 153, 187, 221, 255) = 729 colors
        let samples: [u8; 9] = [0, 17, 51, 85, 119, 153, 187, 221, 255];
        let mut bgr = Vec::with_capacity(samples.len().pow(3) * 3);
        for &r in &samples {
            for &g in &samples {
                for &b in &samples {
                    bgr.push(b);
                    bgr.push(g);
                    bgr.push(r);
                }
            }
        }
        let n = samples.len().pow(3) as i32;
        let mut mat = Mat::new_rows_cols_with_default(1, n, CV_8UC3, Scalar::all(0.0)).unwrap();
        mat.data_bytes_mut().unwrap().copy_from_slice(&bgr);

        let mut cv_gray = Mat::default();
        imgproc::cvt_color_def(&mat, &mut cv_gray, imgproc::COLOR_BGR2GRAY).unwrap();
        let cv_gray_bytes = cv_gray.data_bytes().unwrap();

        let mut cv_hsv = Mat::default();
        imgproc::cvt_color_def(&mat, &mut cv_hsv, imgproc::COLOR_BGR2HSV).unwrap();
        let cv_hsv_bytes = cv_hsv.data_bytes().unwrap();

        let pure_gray = bgr_to_gray_plane(&bgr);
        let pure_hsv = bgr_to_hsv_plane(&bgr);

        for i in 0..(n as usize) {
            let diff_g = (pure_gray[i] as i32 - cv_gray_bytes[i] as i32).abs();
            assert!(
                diff_g <= 1,
                "gray mismatch at idx {i}: pure={} cv={}",
                pure_gray[i],
                cv_gray_bytes[i]
            );
            for ch in 0..3 {
                let p = pure_hsv[i * 3 + ch] as i32;
                let c = cv_hsv_bytes[i * 3 + ch] as i32;
                let diff = if ch == 0 {
                    let raw = (p - c).abs();
                    raw.min(180 - raw)
                } else {
                    (p - c).abs()
                };
                assert!(
                    diff <= 1,
                    "hsv ch={ch} mismatch at idx {i} (bgr={:?}): pure={:?} cv={:?}",
                    &bgr[i * 3..i * 3 + 3],
                    &pure_hsv[i * 3..i * 3 + 3],
                    &cv_hsv_bytes[i * 3..i * 3 + 3]
                );
            }
        }
    }

    #[test]
    fn pure_morph_close_3x3_matches_opencv_bit_for_bit() {
        let w = 13usize;
        let h = 11usize;
        let mut mask = vec![0u8; w * h];
        // Border pixels, 1px holes, isolated dots, and L-shapes
        for y in 0..h {
            for x in 0..w {
                if (x == 0 && y < 4)
                    || (y == h - 1 && x > 7)
                    || ((2..=6).contains(&x) && (2..=6).contains(&y) && !(x == 4 && y == 4))
                    || (x == 9 && y == 3)
                    || (x == 11 && y == 3)
                {
                    mask[y * w + x] = 255;
                }
            }
        }

        let mut cv_in =
            Mat::new_rows_cols_with_default(h as i32, w as i32, CV_8UC1, Scalar::all(0.0)).unwrap();
        cv_in.data_bytes_mut().unwrap().copy_from_slice(&mask);
        let kernel = imgproc::get_structuring_element(
            imgproc::MORPH_RECT,
            core::Size::new(3, 3),
            core::Point::new(-1, -1),
        )
        .unwrap();
        let mut cv_out = Mat::default();
        imgproc::morphology_ex(
            &cv_in,
            &mut cv_out,
            imgproc::MORPH_CLOSE,
            &kernel,
            core::Point::new(-1, -1),
            1,
            core::BORDER_REPLICATE,
            Scalar::all(0.0),
        )
        .unwrap();

        let pure_out = morph_close_3x3_replicate(&mask, w, h);
        assert_eq!(pure_out.as_slice(), cv_out.data_bytes().unwrap());
    }

    #[test]
    fn pure_color_count_matches_opencv_match_template_ex_for_hsv_and_rgb() {
        let fw = 96u32;
        let fh = 64u32;
        let mut rgba = vec![20u8; (fw * fh * 4) as usize];
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        // Stamp a bright orange-red badge at (36, 20), size 24x16
        let tw = 24usize;
        let th = 16usize;
        let mut tpl_rgb = vec![0u8; tw * th * 3];
        for y in 0..th {
            for x in 0..tw {
                let is_badge = (3..tw - 3).contains(&x) && (3..th - 3).contains(&y);
                let (r, g, b) = if is_badge {
                    (235u8, 95u8, 30u8)
                } else {
                    (25u8, 30u8, 40u8)
                };
                let t_idx = (y * tw + x) * 3;
                tpl_rgb[t_idx] = r;
                tpl_rgb[t_idx + 1] = g;
                tpl_rgb[t_idx + 2] = b;

                let f_idx = (((20 + y) * fw as usize) + (36 + x)) * 4;
                rgba[f_idx] = r;
                rgba[f_idx + 1] = g;
                rgba[f_idx + 2] = b;
                rgba[f_idx + 3] = 255;
            }
        }
        let frame = Frame::new("color-parity", fw, fh, rgba);
        let templ = TemplateData::from_rgb("badge.png", tw as u32, th as u32, &tpl_rgb);
        let roi = Some(Rect::new(10, 8, 76, 48));

        // 1. HSVCount + pure_color + color_with_close
        let hsv_opts = TemplateMatchOptions {
            method: MatchMethod::HsvCount,
            mask_range: None,
            color_scales: vec![ColorRange::Color {
                lower: [0, 120, 150],
                upper: [25, 255, 255],
            }],
            color_with_close: true,
            pure_color: true,
        };
        let cv_hsv = match_template_ex(&frame, roi, &templ, 0.8, &hsv_opts).unwrap();
        let pure_hsv = match_pure_color_count(&frame, roi, &templ, 0.8, &hsv_opts).unwrap();
        assert_eq!(pure_hsv.rect, cv_hsv.rect);
        assert!(
            (pure_hsv.score - cv_hsv.score).abs() <= 1e-5,
            "HSVCount parity mismatch: pure={} cv={}",
            pure_hsv.score,
            cv_hsv.score
        );
        assert!(pure_hsv.matched);

        // 2. RGBCount + pure_color
        let rgb_opts = TemplateMatchOptions {
            method: MatchMethod::RgbCount,
            mask_range: None,
            color_scales: vec![ColorRange::Color {
                lower: [200, 60, 0],
                upper: [255, 130, 60],
            }],
            color_with_close: false,
            pure_color: true,
        };
        let cv_rgb = match_template_ex(&frame, roi, &templ, 0.8, &rgb_opts).unwrap();
        let pure_rgb = match_pure_color_count(&frame, roi, &templ, 0.8, &rgb_opts).unwrap();
        assert_eq!(pure_rgb.rect, cv_rgb.rect);
        assert!(
            (pure_rgb.score - cv_rgb.score).abs() <= 1e-5,
            "RGBCount parity mismatch: pure={} cv={}",
            pure_rgb.score,
            cv_rgb.score
        );
        assert!(pure_rgb.matched);
    }

    #[test]
    fn pure_match_template_ex_masked_ccoeff_and_combined_hsv_match_opencv() {
        let fw = 84u32;
        let fh = 60u32;
        let mut rgba = vec![0u8; (fw * fh * 4) as usize];
        for y in 0..fh as usize {
            for x in 0..fw as usize {
                let idx = (y * fw as usize + x) * 4;
                rgba[idx] = ((x * 3 + y * 2) % 70 + 15) as u8;
                rgba[idx + 1] = ((x * 2 + y * 5) % 70 + 15) as u8;
                rgba[idx + 2] = ((x * 4 + y) % 70 + 15) as u8;
                rgba[idx + 3] = 255;
            }
        }
        // Build a 20x14 template with a black border (masked out by maskRange=(80, 255))
        // and a bright textured orange interior stamped at (28, 18).
        let tw = 20usize;
        let th = 14usize;
        let mut tpl_rgb = vec![0u8; tw * th * 3];
        for y in 0..th {
            for x in 0..tw {
                let inside = (2..tw - 2).contains(&x) && (2..th - 2).contains(&y);
                let (r, g, b) = if inside {
                    (
                        (180 + (x * 4) % 60) as u8,
                        (95 + (y * 5) % 55) as u8,
                        (40 + ((x + y) * 3) % 45) as u8,
                    )
                } else {
                    (5u8, 5u8, 5u8)
                };
                let t_idx = (y * tw + x) * 3;
                tpl_rgb[t_idx] = r;
                tpl_rgb[t_idx + 1] = g;
                tpl_rgb[t_idx + 2] = b;

                // Stamp ONLY the interior onto the frame so the masked border has different background!
                if inside {
                    let f_idx = (((18 + y) * fw as usize) + (28 + x)) * 4;
                    rgba[f_idx] = r;
                    rgba[f_idx + 1] = g;
                    rgba[f_idx + 2] = b;
                    rgba[f_idx + 3] = 255;
                }
            }
        }

        let frame = Frame::new("masked-parity", fw, fh, rgba);
        let templ = TemplateData::from_rgb("masked.png", tw as u32, th as u32, &tpl_rgb);
        let roi = Some(Rect::new(12, 8, 60, 44));

        // 1. Masked Ccoeff
        let masked_opts = TemplateMatchOptions {
            method: MatchMethod::Ccoeff,
            mask_range: Some((80, 255)),
            color_scales: Vec::new(),
            color_with_close: false,
            pure_color: false,
        };
        let cv_m = match_template_ex(&frame, roi, &templ, 0.9, &masked_opts).unwrap();
        let pure_m = match_template_ex_pure(&frame, roi, &templ, 0.9, &masked_opts).unwrap();
        assert_eq!(pure_m.rect, cv_m.rect);
        assert!(
            (pure_m.score - cv_m.score).abs() <= 1e-4,
            "masked Ccoeff parity mismatch: pure={} cv={}",
            pure_m.score,
            cv_m.score
        );
        assert!(pure_m.matched);

        // 2. Combined HSVCount (pure_color = false -> ZNCC * F1) with maskRange + color_with_close
        let combined_opts = TemplateMatchOptions {
            method: MatchMethod::HsvCount,
            mask_range: Some((80, 255)),
            color_scales: vec![ColorRange::Color {
                lower: [0, 80, 120],
                upper: [35, 255, 255],
            }],
            color_with_close: true,
            pure_color: false,
        };
        let cv_c = match_template_ex(&frame, roi, &templ, 0.85, &combined_opts).unwrap();
        let pure_c = match_template_ex_pure(&frame, roi, &templ, 0.85, &combined_opts).unwrap();
        assert_eq!(pure_c.rect, cv_c.rect);
        assert!(
            (pure_c.score - cv_c.score).abs() <= 1e-4,
            "combined HSVCount parity mismatch: pure={} cv={}",
            pure_c.score,
            cv_c.score
        );
        assert!(pure_c.matched);
    }
}
