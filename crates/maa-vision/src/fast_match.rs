//! Pure-Rust zero-OpenCV 3-channel `TM_CCOEFF_NORMED` (ZNCC) template matching fast-path.
//!
//! Mathematically matches OpenCV's 3-channel `TM_CCOEFF_NORMED` formula using 2D integral images
//! (O(1) patch variance per candidate) plus an optional 2× coarse-to-fine pyramid accelerator:
//! - Zero OpenCV FFI calls, zero `Mat` copies, zero `unsafe`.
//! - Safe on flat/all-black patches (never produces `NaN`).
//! - Lays the foundation for optional OpenCV-free builds and fast small-ROI button matching.

use maa_types::frame::{DirtyTileMask, Frame};
use maa_types::geometry::Rect;

/// Result of a pure-Rust ZNCC template match.
#[derive(Debug, Clone, PartialEq)]
pub struct FastMatchResult {
    pub score: f64,
    pub threshold: f64,
    pub matched: bool,
    pub rect: Option<Rect>,
    pub used_pyramid: bool,
}

/// Precomputed zero-mean 3-channel RGB template for repeated ZNCC matching.
#[derive(Debug, Clone)]
pub struct PreparedRgbTemplate {
    pub width: usize,
    pub height: usize,
    /// Interleaved zero-mean RGB values (`[r0, g0, b0, r1, g1, b1, ...]`).
    zero_mean_rgb: Vec<f32>,
    /// Total zero-mean energy across all 3 channels: `sum_c sum_{u,v} (T_c - mean_c)^2`.
    energy: f64,
}

impl PreparedRgbTemplate {
    /// Build a zero-mean template from interleaved RGB bytes (`width * height * 3`).
    pub fn from_rgb(width: u32, height: u32, rgb: &[u8]) -> Option<Self> {
        let w = width as usize;
        let h = height as usize;
        let n = w.checked_mul(h)?;
        if n == 0 || rgb.len() != n.checked_mul(3)? {
            return None;
        }

        let mut sum = [0.0f64; 3];
        for i in 0..n {
            let base = i * 3;
            sum[0] += f64::from(rgb[base]);
            sum[1] += f64::from(rgb[base + 1]);
            sum[2] += f64::from(rgb[base + 2]);
        }
        let inv_n = 1.0 / (n as f64);
        let mean = [sum[0] * inv_n, sum[1] * inv_n, sum[2] * inv_n];

        let mut zero_mean_rgb = Vec::with_capacity(n * 3);
        let mut energy = 0.0f64;
        for i in 0..n {
            let base = i * 3;
            for c in 0..3 {
                let d = f64::from(rgb[base + c]) - mean[c];
                energy += d * d;
                zero_mean_rgb.push(d as f32);
            }
        }

        Some(Self {
            width: w,
            height: h,
            zero_mean_rgb,
            energy,
        })
    }

    /// Build a zero-mean template from interleaved BGR bytes (`TemplateData.bgr`).
    pub fn from_bgr(width: u32, height: u32, bgr: &[u8]) -> Option<Self> {
        let w = width as usize;
        let h = height as usize;
        let n = w.checked_mul(h)?;
        if n == 0 || bgr.len() != n.checked_mul(3)? {
            return None;
        }
        let mut rgb = Vec::with_capacity(bgr.len());
        for i in 0..n {
            let base = i * 3;
            rgb.push(bgr[base + 2]);
            rgb.push(bgr[base + 1]);
            rgb.push(bgr[base]);
        }
        Self::from_rgb(width, height, &rgb)
    }

    pub fn energy(&self) -> f64 {
        self.energy
    }
}

/// 2D summed-area tables (sum and sum-of-squares) for an RGB ROI, enabling O(1) patch variance.
struct RgbIntegral {
    width: usize,
    height: usize,
    stride: usize,
    sum: [Vec<f64>; 3],
    sq_sum: [Vec<f64>; 3],
    /// Contiguous RGB copy of the ROI for cache-friendly inner dot products.
    rgb: Vec<u8>,
}

impl RgbIntegral {
    fn from_frame_roi(frame: &Frame, roi: Rect) -> Option<Self> {
        if !frame.is_valid() || roi.w <= 0 || roi.h <= 0 || roi.x < 0 || roi.y < 0 {
            return None;
        }
        let rx = roi.x as usize;
        let ry = roi.y as usize;
        let rw = roi.w as usize;
        let rh = roi.h as usize;
        if rx + rw > frame.width as usize || ry + rh > frame.height as usize {
            return None;
        }

        let fw = frame.width as usize;
        let mut rgb = Vec::with_capacity(rw * rh * 3);
        for y in 0..rh {
            let row_start = ((ry + y) * fw + rx) * 4;
            for x in 0..rw {
                let idx = row_start + x * 4;
                rgb.push(frame.rgba[idx]);
                rgb.push(frame.rgba[idx + 1]);
                rgb.push(frame.rgba[idx + 2]);
            }
        }
        Some(Self::from_rgb(rw, rh, rgb))
    }

    fn from_rgb(width: usize, height: usize, rgb: Vec<u8>) -> Self {
        let stride = width + 1;
        let table_len = stride * (height + 1);
        let mut sum = [
            vec![0.0f64; table_len],
            vec![0.0f64; table_len],
            vec![0.0f64; table_len],
        ];
        let mut sq_sum = [
            vec![0.0f64; table_len],
            vec![0.0f64; table_len],
            vec![0.0f64; table_len],
        ];

        for y in 0..height {
            let mut row_s = [0.0f64; 3];
            let mut row_sq = [0.0f64; 3];
            for x in 0..width {
                let px_base = (y * width + x) * 3;
                let dst = (y + 1) * stride + (x + 1);
                let above = y * stride + (x + 1);
                for c in 0..3 {
                    let v = f64::from(rgb[px_base + c]);
                    row_s[c] += v;
                    row_sq[c] += v * v;
                    sum[c][dst] = sum[c][above] + row_s[c];
                    sq_sum[c][dst] = sq_sum[c][above] + row_sq[c];
                }
            }
        }

        Self {
            width,
            height,
            stride,
            sum,
            sq_sum,
            rgb,
        }
    }

    #[inline]
    fn rect_sum(table: &[f64], stride: usize, x: usize, y: usize, w: usize, h: usize) -> f64 {
        let x2 = x + w;
        let y2 = y + h;
        table[y2 * stride + x2] - table[y * stride + x2] - table[y2 * stride + x]
            + table[y * stride + x]
    }

    #[inline]
    fn zncc_at(&self, tmpl: &PreparedRgbTemplate, ox: usize, oy: usize) -> f64 {
        if tmpl.energy <= 1e-12 {
            return 0.0;
        }
        let tw = tmpl.width;
        let th = tmpl.height;
        let n = (tw * th) as f64;

        let mut img_var = 0.0f64;
        for c in 0..3 {
            let s = Self::rect_sum(&self.sum[c], self.stride, ox, oy, tw, th);
            let sq = Self::rect_sum(&self.sq_sum[c], self.stride, ox, oy, tw, th);
            let var_c = (sq - (s * s) / n).max(0.0);
            img_var += var_c;
        }
        let denom = (tmpl.energy * img_var).sqrt();
        if denom <= 1e-12 || !denom.is_finite() {
            return 0.0;
        }

        let mut dot = 0.0f64;
        let img_row_stride = self.width * 3;
        let tmpl_row_stride = tw * 3;
        for ty in 0..th {
            let img_row = (oy + ty) * img_row_stride + ox * 3;
            let tmpl_row = ty * tmpl_row_stride;
            let i_slice = &self.rgb[img_row..img_row + tmpl_row_stride];
            let t_slice = &tmpl.zero_mean_rgb[tmpl_row..tmpl_row + tmpl_row_stride];
            for (&iv, &tv) in i_slice.iter().zip(t_slice.iter()) {
                dot += f64::from(iv) * f64::from(tv);
            }
        }
        (dot / denom).clamp(-1.0, 1.0)
    }

    /// Finds the maximum ZNCC score and `(ox, oy)` within sub-rectangle `(sx, sy, sw, sh)` of
    /// this integral table. Uses exact 2D FFT cross-correlation when search cost exceeds
    /// [`crate::fft2d::FFT_CROSSOVER_OPS`], falling back to tight spatial loops for small ROIs.
    fn best_zncc_in_subrect(
        &self,
        tmpl: &PreparedRgbTemplate,
        sx: usize,
        sy: usize,
        sw: usize,
        sh: usize,
    ) -> (f64, usize, usize) {
        let tw = tmpl.width;
        let th = tmpl.height;
        if tmpl.energy <= 1e-12 || sw < tw || sh < th {
            return (0.0, sx, sy);
        }
        let out_w = sw - tw + 1;
        let out_h = sh - th + 1;
        let ops = out_w
            .saturating_mul(out_h)
            .saturating_mul(tw.saturating_mul(th));

        if ops < crate::fft2d::FFT_CROSSOVER_OPS {
            let mut best_score = f64::NEG_INFINITY;
            let mut best_pos = (sx, sy);
            for oy in sy..=(sy + out_h - 1) {
                for ox in sx..=(sx + out_w - 1) {
                    let s = self.zncc_at(tmpl, ox, oy);
                    if s > best_score {
                        best_score = s;
                        best_pos = (ox, oy);
                    }
                }
            }
            if !best_score.is_finite() {
                best_score = 0.0;
            }
            return (best_score, best_pos.0, best_pos.1);
        }

        // Exact 3-channel overlap-save 2D FFT cross-correlation directly from interleaved RGB.
        let mut dot_map = vec![0.0f64; out_w * out_h];
        crate::fft2d::accumulate_ccorr_2d_fft_rgb_u8_zero_mean(
            &self.rgb,
            self.width,
            sx,
            sy,
            sw,
            sh,
            &tmpl.zero_mean_rgb,
            tw,
            th,
            &mut dot_map,
        );

        let n = (tw * th) as f64;
        let mut best_score = f64::NEG_INFINITY;
        let mut best_pos = (sx, sy);
        for dy in 0..out_h {
            let oy = sy + dy;
            let row_off = dy * out_w;
            for dx in 0..out_w {
                let ox = sx + dx;
                let mut img_var = 0.0f64;
                for c in 0..3 {
                    let s = Self::rect_sum(&self.sum[c], self.stride, ox, oy, tw, th);
                    let sq = Self::rect_sum(&self.sq_sum[c], self.stride, ox, oy, tw, th);
                    img_var += (sq - (s * s) / n).max(0.0);
                }
                let denom = (tmpl.energy * img_var).sqrt();
                let score = if denom <= 1e-12 || !denom.is_finite() {
                    0.0
                } else {
                    (dot_map[row_off + dx] / denom).clamp(-1.0, 1.0)
                };
                if score > best_score {
                    best_score = score;
                    best_pos = (ox, oy);
                }
            }
        }
        if !best_score.is_finite() {
            best_score = 0.0;
        }
        (best_score, best_pos.0, best_pos.1)
    }
}

fn box_downsample_2x_rgb(width: usize, height: usize, rgb: &[u8]) -> (usize, usize, Vec<u8>) {
    let dw = (width / 2).max(1);
    let dh = (height / 2).max(1);
    let mut out = Vec::with_capacity(dw * dh * 3);
    for dy in 0..dh {
        let y0 = (dy * 2).min(height - 1);
        let y1 = (y0 + 1).min(height - 1);
        for dx in 0..dw {
            let x0 = (dx * 2).min(width - 1);
            let x1 = (x0 + 1).min(width - 1);
            let p00 = (y0 * width + x0) * 3;
            let p10 = (y0 * width + x1) * 3;
            let p01 = (y1 * width + x0) * 3;
            let p11 = (y1 * width + x1) * 3;
            for c in 0..3 {
                let avg = (u16::from(rgb[p00 + c])
                    + u16::from(rgb[p10 + c])
                    + u16::from(rgb[p01 + c])
                    + u16::from(rgb[p11 + c])
                    + 2)
                    / 4;
                out.push(avg as u8);
            }
        }
    }
    (dw, dh, out)
}

fn box_downsample_2x_template(width: u32, height: u32, rgb: &[u8]) -> Option<PreparedRgbTemplate> {
    let (dw, dh, down) = box_downsample_2x_rgb(width as usize, height as usize, rgb);
    PreparedRgbTemplate::from_rgb(dw as u32, dh as u32, &down)
}

/// Exact exhaustive 3-channel `TM_CCOEFF_NORMED` (ZNCC) template match in pure Rust.
pub fn match_template_zncc_exact(
    frame: &Frame,
    tmpl: &PreparedRgbTemplate,
    roi: Option<Rect>,
    threshold: f64,
) -> FastMatchResult {
    let region = match roi {
        Some(r) => match r.clamp_to(frame.width as i32, frame.height as i32) {
            Some(c) => c,
            None => {
                return FastMatchResult {
                    score: 0.0,
                    threshold,
                    matched: false,
                    rect: None,
                    used_pyramid: false,
                }
            }
        },
        None => Rect::new(0, 0, frame.width as i32, frame.height as i32),
    };

    let Some(integral) = RgbIntegral::from_frame_roi(frame, region) else {
        return FastMatchResult {
            score: 0.0,
            threshold,
            matched: false,
            rect: None,
            used_pyramid: false,
        };
    };
    if tmpl.width > integral.width || tmpl.height > integral.height || tmpl.energy <= 1e-12 {
        return FastMatchResult {
            score: 0.0,
            threshold,
            matched: false,
            rect: None,
            used_pyramid: false,
        };
    }

    let (best_score, best_ox, best_oy) =
        integral.best_zncc_in_subrect(tmpl, 0, 0, integral.width, integral.height);
    let best_pos = (best_ox, best_oy);
    let matched = best_score >= threshold;
    let rect = Some(Rect::new(
        region.x + best_pos.0 as i32,
        region.y + best_pos.1 as i32,
        tmpl.width as i32,
        tmpl.height as i32,
    ));
    FastMatchResult {
        score: best_score,
        threshold,
        matched,
        rect,
        used_pyramid: false,
    }
}

/// 2× coarse-to-fine pyramid 3-channel ZNCC template match in pure Rust.
///
/// Automatically falls back to [`match_template_zncc_exact`] when the template (`<16×16`) or
/// search area (`<24×24`) is already tiny. Otherwise scans a 2× box-downsampled pyramid to find
/// the top 6 distinct coarse peaks and verifies exact full-resolution ZNCC in a `±3px` window
/// around each peak.
pub fn match_template_zncc_pyramid(
    frame: &Frame,
    tmpl_width: u32,
    tmpl_height: u32,
    tmpl_rgb: &[u8],
    roi: Option<Rect>,
    threshold: f64,
) -> FastMatchResult {
    let Some(full_tmpl) = PreparedRgbTemplate::from_rgb(tmpl_width, tmpl_height, tmpl_rgb) else {
        return FastMatchResult {
            score: 0.0,
            threshold,
            matched: false,
            rect: None,
            used_pyramid: false,
        };
    };

    let region = match roi {
        Some(r) => match r.clamp_to(frame.width as i32, frame.height as i32) {
            Some(c) => c,
            None => {
                return FastMatchResult {
                    score: 0.0,
                    threshold,
                    matched: false,
                    rect: None,
                    used_pyramid: false,
                }
            }
        },
        None => Rect::new(0, 0, frame.width as i32, frame.height as i32),
    };

    if full_tmpl.width < 16
        || full_tmpl.height < 16
        || (region.w as usize) < full_tmpl.width + 8
        || (region.h as usize) < full_tmpl.height + 8
    {
        return match_template_zncc_exact(frame, &full_tmpl, Some(region), threshold);
    }

    let Some(full_integral) = RgbIntegral::from_frame_roi(frame, region) else {
        return FastMatchResult {
            score: 0.0,
            threshold,
            matched: false,
            rect: None,
            used_pyramid: false,
        };
    };
    let Some(coarse_tmpl) = box_downsample_2x_template(tmpl_width, tmpl_height, tmpl_rgb) else {
        return match_template_zncc_exact(frame, &full_tmpl, Some(region), threshold);
    };
    let (cw, ch, coarse_rgb) = box_downsample_2x_rgb(
        full_integral.width,
        full_integral.height,
        &full_integral.rgb,
    );
    if coarse_tmpl.width > cw || coarse_tmpl.height > ch || coarse_tmpl.energy <= 1e-12 {
        return match_template_zncc_exact(frame, &full_tmpl, Some(region), threshold);
    }
    let coarse_integral = RgbIntegral::from_rgb(cw, ch, coarse_rgb);

    // Keep top 6 well-separated coarse peaks (minimum 4 coarse pixels apart)
    let coarse_out_w = cw - coarse_tmpl.width + 1;
    let coarse_out_h = ch - coarse_tmpl.height + 1;
    let coarse_ops = coarse_out_w
        .saturating_mul(coarse_out_h)
        .saturating_mul(coarse_tmpl.width.saturating_mul(coarse_tmpl.height));
    let mut peaks: Vec<(f64, usize, usize)> = Vec::with_capacity(8);
    let push_peak = |peaks: &mut Vec<(f64, usize, usize)>, s: f64, cx: usize, cy: usize| {
        if peaks.len() < 6 || s > peaks.last().map_or(f64::NEG_INFINITY, |p| p.0) {
            if let Some(existing) = peaks
                .iter_mut()
                .find(|p| p.1.abs_diff(cx) <= 2 && p.2.abs_diff(cy) <= 2)
            {
                if s > existing.0 {
                    *existing = (s, cx, cy);
                }
            } else {
                peaks.push((s, cx, cy));
            }
            peaks.sort_by(|a, b| b.0.total_cmp(&a.0));
            peaks.truncate(6);
        }
    };

    if coarse_ops >= crate::fft2d::FFT_CROSSOVER_OPS {
        let mut dot_map = vec![0.0f64; coarse_out_w * coarse_out_h];
        crate::fft2d::accumulate_ccorr_2d_fft_rgb_u8_zero_mean(
            &coarse_integral.rgb,
            coarse_integral.width,
            0,
            0,
            coarse_integral.width,
            coarse_integral.height,
            &coarse_tmpl.zero_mean_rgb,
            coarse_tmpl.width,
            coarse_tmpl.height,
            &mut dot_map,
        );
        let n = (coarse_tmpl.width * coarse_tmpl.height) as f64;
        for cy in 0..coarse_out_h {
            let row_off = cy * coarse_out_w;
            for cx in 0..coarse_out_w {
                let mut img_var = 0.0f64;
                for c in 0..3 {
                    let s = RgbIntegral::rect_sum(
                        &coarse_integral.sum[c],
                        coarse_integral.stride,
                        cx,
                        cy,
                        coarse_tmpl.width,
                        coarse_tmpl.height,
                    );
                    let sq = RgbIntegral::rect_sum(
                        &coarse_integral.sq_sum[c],
                        coarse_integral.stride,
                        cx,
                        cy,
                        coarse_tmpl.width,
                        coarse_tmpl.height,
                    );
                    img_var += (sq - (s * s) / n).max(0.0);
                }
                let denom = (coarse_tmpl.energy * img_var).sqrt();
                let score = if denom <= 1e-12 || !denom.is_finite() {
                    0.0
                } else {
                    (dot_map[row_off + cx] / denom).clamp(-1.0, 1.0)
                };
                push_peak(&mut peaks, score, cx, cy);
            }
        }
    } else {
        for cy in 0..coarse_out_h {
            for cx in 0..coarse_out_w {
                let s = coarse_integral.zncc_at(&coarse_tmpl, cx, cy);
                push_peak(&mut peaks, s, cx, cy);
            }
        }
    }

    let max_ox = full_integral.width - full_tmpl.width;
    let max_oy = full_integral.height - full_tmpl.height;
    let mut best_score = f64::NEG_INFINITY;
    let mut best_pos = (0usize, 0usize);

    for &(_, cx, cy) in &peaks {
        let center_x = (cx * 2).min(max_ox);
        let center_y = (cy * 2).min(max_oy);
        let x0 = center_x.saturating_sub(3);
        let x1 = (center_x + 3).min(max_ox);
        let y0 = center_y.saturating_sub(3);
        let y1 = (center_y + 3).min(max_oy);
        for oy in y0..=y1 {
            for ox in x0..=x1 {
                let s = full_integral.zncc_at(&full_tmpl, ox, oy);
                if s > best_score {
                    best_score = s;
                    best_pos = (ox, oy);
                }
            }
        }
    }

    if !best_score.is_finite() {
        best_score = 0.0;
    }
    let matched = best_score >= threshold;
    let rect = Some(Rect::new(
        region.x + best_pos.0 as i32,
        region.y + best_pos.1 as i32,
        full_tmpl.width as i32,
        full_tmpl.height as i32,
    ));
    FastMatchResult {
        score: best_score,
        threshold,
        matched,
        rect,
        used_pyramid: true,
    }
}

/// Dirty-tile-aware pure-Rust ZNCC matching: if `cached` is present and none of the 256 frame
/// tiles overlapping `roi` changed in `dirty_mask`, reuses `cached` with zero pixel work.
///
/// Returns `(result, reused_cache)`.
pub fn match_template_zncc_if_dirty(
    frame: &Frame,
    template: &PreparedRgbTemplate,
    roi: Rect,
    dirty_mask: &DirtyTileMask,
    cached: Option<&FastMatchResult>,
    threshold: f64,
) -> (FastMatchResult, bool) {
    if let Some(prev) = cached {
        if !dirty_mask.intersects_rect(roi, frame.width, frame.height) {
            let mut reused = prev.clone();
            if reused.threshold.to_bits() != threshold.to_bits() {
                reused.threshold = threshold;
                reused.matched = reused.rect.is_some() && reused.score >= threshold;
            }
            return (reused, true);
        }
    }
    let res = match_template_zncc_exact(frame, template, Some(roi), threshold);
    (res, false)
}

/// Reusable full-frame 2D integral cache for running multiple ZNCC template / ROI queries
/// against the same [`Frame`] with a single `RGBA -> RGB` pass and a single summed-area build.
///
/// For frames up to 4K resolution, 3-channel `u8` pixel sums and squared sums stay strictly
/// within `f64`'s 53-bit exact integer mantissa, so `match_exact` produces bit-for-bit identical
/// scores and coordinates to [`match_template_zncc_exact`] while amortizing integral construction
/// across all button/state probes on that frame.
pub struct FastMatchFrameCache {
    integral: RgbIntegral,
}

impl FastMatchFrameCache {
    /// Build a reusable full-frame integral cache from an RGBA [`Frame`].
    pub fn from_frame(frame: &Frame) -> Option<Self> {
        let full = Rect::new(0, 0, frame.width as i32, frame.height as i32);
        let integral = RgbIntegral::from_frame_roi(frame, full)?;
        Some(Self { integral })
    }

    pub fn width(&self) -> u32 {
        self.integral.width as u32
    }

    pub fn height(&self) -> u32 {
        self.integral.height as u32
    }

    /// Exact exhaustive 3-channel ZNCC match within an optional `roi` using the cached integral.
    pub fn match_exact(
        &self,
        tmpl: &PreparedRgbTemplate,
        roi: Option<Rect>,
        threshold: f64,
    ) -> FastMatchResult {
        let fw = self.integral.width as i32;
        let fh = self.integral.height as i32;
        let region = match roi {
            Some(r) => match r.clamp_to(fw, fh) {
                Some(c) => c,
                None => {
                    return FastMatchResult {
                        score: 0.0,
                        threshold,
                        matched: false,
                        rect: None,
                        used_pyramid: false,
                    }
                }
            },
            None => Rect::new(0, 0, fw, fh),
        };

        let rx = region.x as usize;
        let ry = region.y as usize;
        let rw = region.w as usize;
        let rh = region.h as usize;
        if tmpl.width > rw || tmpl.height > rh || tmpl.energy <= 1e-12 {
            return FastMatchResult {
                score: 0.0,
                threshold,
                matched: false,
                rect: None,
                used_pyramid: false,
            };
        }

        let (best_score, best_ox, best_oy) =
            self.integral.best_zncc_in_subrect(tmpl, rx, ry, rw, rh);
        let best_pos = (best_ox, best_oy);
        let matched = best_score >= threshold;
        let rect = Some(Rect::new(
            best_pos.0 as i32,
            best_pos.1 as i32,
            tmpl.width as i32,
            tmpl.height as i32,
        ));
        FastMatchResult {
            score: best_score,
            threshold,
            matched,
            rect,
            used_pyramid: false,
        }
    }

    /// Dirty-tile-aware ZNCC match backed by the cached full-frame integral.
    ///
    /// Returns `(result, reused_cache)`.
    pub fn match_if_dirty(
        &self,
        tmpl: &PreparedRgbTemplate,
        roi: Rect,
        dirty_mask: &DirtyTileMask,
        cached: Option<&FastMatchResult>,
        threshold: f64,
    ) -> (FastMatchResult, bool) {
        if let Some(prev) = cached {
            if !dirty_mask.intersects_rect(roi, self.width(), self.height()) {
                let mut reused = prev.clone();
                if reused.threshold.to_bits() != threshold.to_bits() {
                    reused.threshold = threshold;
                    reused.matched = reused.rect.is_some() && reused.score >= threshold;
                }
                return (reused, true);
            }
        }
        let res = self.match_exact(tmpl, Some(roi), threshold);
        (res, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_textured_pattern(w: usize, h: usize) -> Vec<u8> {
        let mut rgb = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let r = (((x * 13 + y * 7) % 200) + 25) as u8;
                let g = (((x * 5 + y * 19) % 180) + 40) as u8;
                let b = ((((x ^ y) * 11) % 190) + 30) as u8;
                rgb.push(r);
                rgb.push(g);
                rgb.push(b);
            }
        }
        rgb
    }

    fn embed_pattern_in_frame(
        fw: usize,
        fh: usize,
        pat_w: usize,
        pat_h: usize,
        pat_rgb: &[u8],
        ox: usize,
        oy: usize,
    ) -> Frame {
        let mut rgba = vec![0u8; fw * fh * 4];
        for y in 0..fh {
            for x in 0..fw {
                let idx = (y * fw + x) * 4;
                // Deterministic textured background distinct from pattern
                rgba[idx] = ((x * 3 + 17) % 90) as u8;
                rgba[idx + 1] = ((y * 4 + 29) % 90) as u8;
                rgba[idx + 2] = (((x + y) * 2 + 11) % 90) as u8;
                rgba[idx + 3] = 255;
            }
        }
        for py in 0..pat_h {
            for px in 0..pat_w {
                let src = (py * pat_w + px) * 3;
                let dst = ((oy + py) * fw + (ox + px)) * 4;
                rgba[dst] = pat_rgb[src];
                rgba[dst + 1] = pat_rgb[src + 1];
                rgba[dst + 2] = pat_rgb[src + 2];
                rgba[dst + 3] = 255;
            }
        }
        Frame::new("test", fw as u32, fh as u32, rgba)
    }

    #[test]
    fn exact_and_pyramid_zncc_find_exact_coordinates_with_unity_score() {
        let pat = make_textured_pattern(24, 24);
        let frame = embed_pattern_in_frame(160, 120, 24, 24, &pat, 73, 41);
        let tmpl = PreparedRgbTemplate::from_rgb(24, 24, &pat).unwrap();

        let exact = match_template_zncc_exact(&frame, &tmpl, None, 0.95);
        assert!(exact.matched);
        assert!(!exact.used_pyramid);
        assert!(exact.score > 0.9999, "exact score={}", exact.score);
        assert_eq!(exact.rect, Some(Rect::new(73, 41, 24, 24)));

        let pyr = match_template_zncc_pyramid(&frame, 24, 24, &pat, None, 0.95);
        assert!(pyr.matched);
        assert!(pyr.used_pyramid);
        assert!(pyr.score > 0.9999, "pyramid score={}", pyr.score);
        assert_eq!(pyr.rect, Some(Rect::new(73, 41, 24, 24)));
    }

    #[test]
    fn zncc_is_invariant_to_linear_brightness_shift_and_safe_on_flat_frames() {
        let pat = make_textured_pattern(16, 16);
        let brightened: Vec<u8> = pat.iter().map(|&v| v.saturating_add(15)).collect();
        let frame = embed_pattern_in_frame(96, 96, 16, 16, &brightened, 30, 20);
        let tmpl = PreparedRgbTemplate::from_rgb(16, 16, &pat).unwrap();

        let res = match_template_zncc_exact(&frame, &tmpl, None, 0.95);
        assert!(res.matched);
        assert!(res.score > 0.98, "shifted score={}", res.score);
        assert_eq!(res.rect, Some(Rect::new(30, 20, 16, 16)));

        // Flat / all-black frame must never NaN or match
        let black = Frame::new("black", 64, 64, vec![0u8; 64 * 64 * 4]);
        let res_black = match_template_zncc_exact(&black, &tmpl, None, 0.5);
        assert!(!res_black.matched);
        assert_eq!(res_black.score, 0.0);
    }

    #[test]
    fn from_bgr_and_dirty_tile_skip_reuse_clean_roi_and_rematch_dirty_roi() {
        let (fw, fh) = (256u32, 128u32);
        let mut rgba = vec![24u8; (fw * fh * 4) as usize];
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        let (tw, th) = (24u32, 16u32);
        let (tx, ty) = (180u32, 72u32);
        let mut bgr = Vec::with_capacity((tw * th * 3) as usize);
        for y in 0..th {
            for x in 0..tw {
                let r = ((x * 7 + y * 5) % 200 + 30) as u8;
                let g = ((x * 3 + y * 11) % 180 + 40) as u8;
                let b = ((x * 9 + y * 2) % 190 + 25) as u8;
                bgr.push(b);
                bgr.push(g);
                bgr.push(r);
                let dst = (((ty + y) * fw + (tx + x)) * 4) as usize;
                rgba[dst] = r;
                rgba[dst + 1] = g;
                rgba[dst + 2] = b;
                rgba[dst + 3] = 255;
            }
        }
        let frame1 = Frame::new("f1", fw, fh, rgba.clone());
        let sig1 = frame1.tile_signature();
        let tmpl = PreparedRgbTemplate::from_bgr(tw, th, &bgr).unwrap();
        let roi = Rect::new(160, 60, 64, 48);

        // Cold match
        let full_dirty = DirtyTileMask::ALL;
        let (hit1, reused1) =
            match_template_zncc_if_dirty(&frame1, &tmpl, roi, &full_dirty, None, 0.95);
        assert!(!reused1);
        assert!(hit1.matched);
        assert_eq!(
            hit1.rect,
            Some(Rect::new(tx as i32, ty as i32, tw as i32, th as i32))
        );

        // Mutate top-left corner far outside ROI -> ROI tiles stay clean -> 0-work cache reuse!
        let mut rgba2 = rgba.clone();
        for y in 0..16u32 {
            for x in 0..16u32 {
                let dst = ((y * fw + x) * 4) as usize;
                rgba2[dst] = 250;
                rgba2[dst + 1] = 250;
                rgba2[dst + 2] = 250;
            }
        }
        let frame2 = Frame::new("f2", fw, fh, rgba2);
        let mask_clean_roi = sig1.diff(&frame2.tile_signature());
        let (hit2, reused2) =
            match_template_zncc_if_dirty(&frame2, &tmpl, roi, &mask_clean_roi, Some(&hit1), 0.95);
        assert!(
            reused2,
            "clean ROI must reuse cached match without scanning"
        );
        assert_eq!(hit2, hit1);

        // Erase template inside ROI -> ROI becomes dirty -> re-matches and sees non-match
        let mut rgba3 = rgba;
        for y in ty..ty + th {
            for x in tx..tx + tw {
                let dst = ((y * fw + x) * 4) as usize;
                rgba3[dst] = 24;
                rgba3[dst + 1] = 24;
                rgba3[dst + 2] = 24;
            }
        }
        let frame3 = Frame::new("f3", fw, fh, rgba3);
        let mask_dirty_roi = sig1.diff(&frame3.tile_signature());
        let (hit3, reused3) =
            match_template_zncc_if_dirty(&frame3, &tmpl, roi, &mask_dirty_roi, Some(&hit1), 0.95);
        assert!(!reused3, "dirty ROI must invalidate cache and re-scan");
        assert!(!hit3.matched);
    }

    #[test]
    fn frame_cache_matches_standalone_exact_bit_for_bit_across_multiple_rois_and_templates() {
        let pat_a = make_textured_pattern(18, 14);
        let pat_b: Vec<u8> = make_textured_pattern(14, 18)
            .into_iter()
            .map(|v| v.wrapping_add(53))
            .collect();
        let mut frame = embed_pattern_in_frame(160, 120, 18, 14, &pat_a, 27, 19);
        // Embed second pattern in bottom-right quadrant
        for py in 0..18usize {
            for px in 0..14usize {
                let s = (py * 14 + px) * 3;
                let d = ((71 + py) * 160 + (113 + px)) * 4;
                frame.rgba[d] = pat_b[s];
                frame.rgba[d + 1] = pat_b[s + 1];
                frame.rgba[d + 2] = pat_b[s + 2];
                frame.rgba[d + 3] = 255;
            }
        }

        let tmpl_a = PreparedRgbTemplate::from_rgb(18, 14, &pat_a).unwrap();
        let tmpl_b = PreparedRgbTemplate::from_rgb(14, 18, &pat_b).unwrap();
        let cache = FastMatchFrameCache::from_frame(&frame).unwrap();
        assert_eq!(cache.width(), 160);
        assert_eq!(cache.height(), 120);

        let roi_a = Rect::new(15, 10, 48, 40);
        let roi_b = Rect::new(100, 60, 50, 50);

        let cached_a = cache.match_exact(&tmpl_a, Some(roi_a), 0.95);
        let direct_a = match_template_zncc_exact(&frame, &tmpl_a, Some(roi_a), 0.95);
        assert_eq!(cached_a, direct_a);
        assert!(cached_a.matched);
        assert_eq!(cached_a.rect, Some(Rect::new(27, 19, 18, 14)));

        let cached_b = cache.match_exact(&tmpl_b, Some(roi_b), 0.95);
        let direct_b = match_template_zncc_exact(&frame, &tmpl_b, Some(roi_b), 0.95);
        assert_eq!(cached_b, direct_b);
        assert!(cached_b.matched);
        assert_eq!(cached_b.rect, Some(Rect::new(113, 71, 14, 18)));

        // Full-frame query (roi = None)
        let cached_full = cache.match_exact(&tmpl_a, None, 0.95);
        let direct_full = match_template_zncc_exact(&frame, &tmpl_a, None, 0.95);
        assert_eq!(cached_full, direct_full);

        // Out-of-bounds ROI returns clean non-match
        let oob = cache.match_exact(&tmpl_a, Some(Rect::new(500, 500, 20, 20)), 0.9);
        assert!(!oob.matched);
        assert_eq!(oob.rect, None);

        // Dirty-tile skip via FastMatchFrameCache::match_if_dirty
        let clean_mask = DirtyTileMask::EMPTY;
        let (reused_res, reused) =
            cache.match_if_dirty(&tmpl_a, roi_a, &clean_mask, Some(&cached_a), 0.95);
        assert!(reused);
        assert_eq!(reused_res, cached_a);
    }

    #[test]
    fn dirty_tile_cache_reuse_updates_matched_when_threshold_changes() {
        let pat = make_textured_pattern(20, 20);
        let frame = embed_pattern_in_frame(128, 96, 20, 20, &pat, 40, 30);
        let tmpl = PreparedRgbTemplate::from_rgb(20, 20, &pat).unwrap();
        let roi = Rect::new(32, 24, 48, 40);
        let clean = DirtyTileMask::EMPTY;

        let prev = FastMatchResult {
            score: 0.88,
            threshold: 0.80,
            matched: true,
            rect: Some(Rect::new(40, 30, 20, 20)),
            used_pyramid: false,
        };

        let (res_hi, reused_hi) =
            match_template_zncc_if_dirty(&frame, &tmpl, roi, &clean, Some(&prev), 0.95);
        assert!(reused_hi);
        assert_eq!(res_hi.threshold, 0.95);
        assert!(!res_hi.matched);

        let cache = FastMatchFrameCache::from_frame(&frame).unwrap();
        let (res_lo, reused_lo) = cache.match_if_dirty(&tmpl, roi, &clean, Some(&res_hi), 0.85);
        assert!(reused_lo);
        assert_eq!(res_lo.threshold, 0.85);
        assert!(res_lo.matched);
    }

    #[test]
    fn pyramid_large_coarse_search_uses_fft_and_finds_exact_match() {
        let pat = make_textured_pattern(64, 48);
        let frame = embed_pattern_in_frame(256, 192, 64, 48, &pat, 117, 83);
        let pyr = match_template_zncc_pyramid(&frame, 64, 48, &pat, None, 0.95);
        assert!(pyr.used_pyramid);
        assert!(pyr.matched);
        assert!(pyr.score > 0.9999, "score={}", pyr.score);
        assert_eq!(pyr.rect, Some(Rect::new(117, 83, 64, 48)));
    }
}
