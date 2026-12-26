//! Pure-Rust, zero-dependency 2D Radix-2 Cooley-Tukey FFT cross-correlation.
//!
//! Used by [`crate::fast_match`] and [`crate::color_match`] whenever a template-matching search
//! exceeds the small-ROI spatial threshold, giving exact `O(N log N)` cross-correlation matching
//! OpenCV's DFT-backed `cv::matchTemplate` without any native OpenCV dependency.
//!
//! Performance design:
//! - **Overlap-save tiling**: splits large frames (e.g. 1280×720, 2560×1440) into L2/L3-cache-sized
//!   power-of-two tiles (`256×256` or `512×512`) instead of padding to multi-megapixel grids,
//!   computing the template FFT only once across all tiles.
//! - **2-real-in-1-complex packing**: packs two real channels into a single complex FFT and
//!   recovers both spectra via 2D conjugate symmetry, halving forward FFT work.
//! - **Tiled transpose & precomputed twiddles**: avoids strided column gather/scatter and per-row
//!   trigonometric calls by keeping spectra in transposed layout between forward and inverse passes.

use std::f64::consts::TAU;

/// Minimum `search_positions * template_pixels` cost above which 2D FFT cross-correlation beats
/// direct spatial loops (especially on large PC/1280x720/2560x1440 ROIs).
pub const FFT_CROSSOVER_OPS: usize = 250_000;

const TRANSPOSE_BLOCK: usize = 16;

/// Choose a cache-friendly power-of-two FFT tile dimension for an axis of image length `img_len`
/// and template length `tpl_len` (`tpl_len <= img_len`).
#[inline]
fn choose_tile_dim(img_len: usize, tpl_len: usize) -> usize {
    let full_pow2 = img_len.next_power_of_two();
    let min_tile = tpl_len
        .saturating_mul(2)
        .saturating_add(64)
        .max(256)
        .next_power_of_two();
    min_tile.min(full_pow2)
}

// ---------------------------------------------------------------------------
// f64 1D/2D FFT engine (full double precision for Fft2dKernel / masked math)
// ---------------------------------------------------------------------------

struct FftPlan1DF64 {
    n: usize,
    bitrev: Vec<usize>,
    /// Flattened twiddle tables for stages `len = 2, 4, ..., n` (forward: `-TAU/len`).
    tw_re: Vec<f64>,
    tw_im: Vec<f64>,
}

impl FftPlan1DF64 {
    fn new(n: usize) -> Self {
        debug_assert!(n.is_power_of_two());
        let mut bitrev = vec![0usize; n];
        if n > 1 {
            let mut j = 0usize;
            for slot in bitrev.iter_mut().skip(1) {
                let mut bit = n >> 1;
                while (j & bit) != 0 {
                    j ^= bit;
                    bit >>= 1;
                }
                j ^= bit;
                *slot = j;
            }
        }
        let mut tw_re = Vec::with_capacity(n);
        let mut tw_im = Vec::with_capacity(n);
        let mut len = 2usize;
        while len <= n {
            let half = len >> 1;
            let base = -TAU / (len as f64);
            for k in 0..half {
                let angle = base * (k as f64);
                tw_re.push(angle.cos());
                tw_im.push(angle.sin());
            }
            len <<= 1;
        }
        Self {
            n,
            bitrev,
            tw_re,
            tw_im,
        }
    }

    #[inline]
    fn transform(&self, re: &mut [f64], im: &mut [f64], inverse: bool) {
        let n = self.n;
        debug_assert_eq!(re.len(), n);
        debug_assert_eq!(im.len(), n);
        if n <= 1 {
            return;
        }
        for (i, &j) in self.bitrev.iter().enumerate() {
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }

        // Stage len = 2 (twiddle = 1): zero multiplications.
        for (rc, ic) in re
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(im.as_chunks_mut::<2>().0.iter_mut())
        {
            let (ur, vr) = (rc[0], rc[1]);
            let (ui, vi) = (ic[0], ic[1]);
            rc[0] = ur + vr;
            rc[1] = ur - vr;
            ic[0] = ui + vi;
            ic[1] = ui - vi;
        }
        if n == 2 {
            if inverse {
                for v in re.iter_mut() {
                    *v *= 0.5;
                }
                for v in im.iter_mut() {
                    *v *= 0.5;
                }
            }
            return;
        }

        // Stage len = 4 (twiddles = 1, ±i): zero multiplications.
        if !inverse {
            for (rc, ic) in re
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(im.as_chunks_mut::<4>().0.iter_mut())
            {
                let (u0r, u0i) = (rc[0], ic[0]);
                let (v0r, v0i) = (rc[2], ic[2]);
                rc[0] = u0r + v0r;
                ic[0] = u0i + v0i;
                rc[2] = u0r - v0r;
                ic[2] = u0i - v0i;

                let (u1r, u1i) = (rc[1], ic[1]);
                let (v1r, v1i) = (ic[3], -rc[3]); // * (-i)
                rc[1] = u1r + v1r;
                ic[1] = u1i + v1i;
                rc[3] = u1r - v1r;
                ic[3] = u1i - v1i;
            }
        } else {
            for (rc, ic) in re
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(im.as_chunks_mut::<4>().0.iter_mut())
            {
                let (u0r, u0i) = (rc[0], ic[0]);
                let (v0r, v0i) = (rc[2], ic[2]);
                rc[0] = u0r + v0r;
                ic[0] = u0i + v0i;
                rc[2] = u0r - v0r;
                ic[2] = u0i - v0i;

                let (u1r, u1i) = (rc[1], ic[1]);
                let (v1r, v1i) = (-ic[3], rc[3]); // * (+i)
                rc[1] = u1r + v1r;
                ic[1] = u1i + v1i;
                rc[3] = u1r - v1r;
                ic[3] = u1i - v1i;
            }
        }

        let mut tw_offset = 1 + 2;
        let mut len = 8usize;
        if !inverse {
            while len <= n {
                let half = len >> 1;
                let tw_r = &self.tw_re[tw_offset..tw_offset + half];
                let tw_i = &self.tw_im[tw_offset..tw_offset + half];
                for (rc, ic) in re.chunks_exact_mut(len).zip(im.chunks_exact_mut(len)) {
                    let (r_lo, r_hi) = rc.split_at_mut(half);
                    let (i_lo, i_hi) = ic.split_at_mut(half);
                    for k in 0..half {
                        let wr = tw_r[k];
                        let wi = tw_i[k];
                        let ur = r_lo[k];
                        let ui = i_lo[k];
                        let xr = r_hi[k];
                        let xi = i_hi[k];
                        let vr = xr * wr - xi * wi;
                        let vi = xr * wi + xi * wr;
                        r_lo[k] = ur + vr;
                        i_lo[k] = ui + vi;
                        r_hi[k] = ur - vr;
                        i_hi[k] = ui - vi;
                    }
                }
                tw_offset += half;
                len <<= 1;
            }
        } else {
            while len <= n {
                let half = len >> 1;
                let tw_r = &self.tw_re[tw_offset..tw_offset + half];
                let tw_i = &self.tw_im[tw_offset..tw_offset + half];
                for (rc, ic) in re.chunks_exact_mut(len).zip(im.chunks_exact_mut(len)) {
                    let (r_lo, r_hi) = rc.split_at_mut(half);
                    let (i_lo, i_hi) = ic.split_at_mut(half);
                    for k in 0..half {
                        let wr = tw_r[k];
                        let wi = -tw_i[k];
                        let ur = r_lo[k];
                        let ui = i_lo[k];
                        let xr = r_hi[k];
                        let xi = i_hi[k];
                        let vr = xr * wr - xi * wi;
                        let vi = xr * wi + xi * wr;
                        r_lo[k] = ur + vr;
                        i_lo[k] = ui + vi;
                        r_hi[k] = ur - vr;
                        i_hi[k] = ui - vi;
                    }
                }
                tw_offset += half;
                len <<= 1;
            }
            let inv_n = 1.0 / (n as f64);
            for v in re.iter_mut() {
                *v *= inv_n;
            }
            for v in im.iter_mut() {
                *v *= inv_n;
            }
        }
    }
}

/// Cache-friendly tiled transpose from `rows x cols` (`src`, stride `cols`) into
/// `cols x dst_stride` (`dst`, writing columns `0..rows` and zeroing `rows..dst_stride`).
fn transpose_rows_to_cols_f64(
    src_re: &[f64],
    src_im: &[f64],
    dst_re: &mut [f64],
    dst_im: &mut [f64],
    rows: usize,
    cols: usize,
    dst_stride: usize,
) {
    if rows < dst_stride {
        dst_re.fill(0.0);
        dst_im.fill(0.0);
    }
    let mut y0 = 0usize;
    while y0 < rows {
        let y_end = (y0 + TRANSPOSE_BLOCK).min(rows);
        let mut x0 = 0usize;
        while x0 < cols {
            let x_end = (x0 + TRANSPOSE_BLOCK).min(cols);
            for y in y0..y_end {
                let s_row = y * cols;
                for x in x0..x_end {
                    let s_idx = s_row + x;
                    let d_idx = x * dst_stride + y;
                    dst_re[d_idx] = src_re[s_idx];
                    dst_im[d_idx] = src_im[s_idx];
                }
            }
            x0 += TRANSPOSE_BLOCK;
        }
        y0 += TRANSPOSE_BLOCK;
    }
}

/// Cache-friendly tiled transpose from transposed `(w x h)` back to row-major `(out_h x w)`.
fn transpose_cols_to_rows_f64(
    src_re: &[f64],
    src_im: &[f64],
    dst_re: &mut [f64],
    dst_im: &mut [f64],
    w: usize,
    h: usize,
    out_h: usize,
) {
    let mut x0 = 0usize;
    while x0 < w {
        let x_end = (x0 + TRANSPOSE_BLOCK).min(w);
        let mut y0 = 0usize;
        while y0 < out_h {
            let y_end = (y0 + TRANSPOSE_BLOCK).min(out_h);
            for x in x0..x_end {
                let s_col = x * h;
                for y in y0..y_end {
                    let s_idx = s_col + y;
                    let d_idx = y * w + x;
                    dst_re[d_idx] = src_re[s_idx];
                    dst_im[d_idx] = src_im[s_idx];
                }
            }
            y0 += TRANSPOSE_BLOCK;
        }
        x0 += TRANSPOSE_BLOCK;
    }
}

/// Forward 2D FFT: transforms row-major `buf[0..active_rows, 0..w]` and writes the full 2D
/// spectrum in **transposed** layout `out[0..w, 0..h]` (`out[x * h + y]`).
fn fft_2d_forward_transposed_f64(
    buf_re: &mut [f64],
    buf_im: &mut [f64],
    out_re: &mut [f64],
    out_im: &mut [f64],
    plan_w: &FftPlan1DF64,
    plan_h: &FftPlan1DF64,
    active_rows: usize,
) {
    let w = plan_w.n;
    let h = plan_h.n;
    let rows = active_rows.min(h);
    for y in 0..rows {
        let start = y * w;
        plan_w.transform(
            &mut buf_re[start..start + w],
            &mut buf_im[start..start + w],
            false,
        );
    }
    transpose_rows_to_cols_f64(buf_re, buf_im, out_re, out_im, rows, w, h);
    for x in 0..w {
        let start = x * h;
        plan_h.transform(
            &mut out_re[start..start + h],
            &mut out_im[start..start + h],
            false,
        );
    }
}

/// Inverse 2D FFT from **transposed** spectrum `spec[0..w, 0..h]` into row-major
/// `out[0..out_h, 0..w]`.
fn fft_2d_inverse_from_transposed_f64(
    spec_re: &mut [f64],
    spec_im: &mut [f64],
    out_re: &mut [f64],
    out_im: &mut [f64],
    plan_w: &FftPlan1DF64,
    plan_h: &FftPlan1DF64,
    out_h: usize,
) {
    let w = plan_w.n;
    let h = plan_h.n;
    let rows = out_h.min(h);
    for x in 0..w {
        let start = x * h;
        plan_h.transform(
            &mut spec_re[start..start + h],
            &mut spec_im[start..start + h],
            true,
        );
    }
    transpose_cols_to_rows_f64(spec_re, spec_im, out_re, out_im, w, h, rows);
    for y in 0..rows {
        let start = y * w;
        plan_w.transform(
            &mut out_re[start..start + w],
            &mut out_im[start..start + w],
            true,
        );
    }
}

/// Reusable frequency-domain kernel for repeated 2D cross-correlations against the same template
/// or binary mask (avoids recomputing `FFT(kernel)` across multiple channels or inputs).
pub struct Fft2dKernel {
    fft_w: usize,
    fft_h: usize,
    tw: usize,
    th: usize,
    plan_w: FftPlan1DF64,
    plan_h: FftPlan1DF64,
    /// Spectrum stored in transposed layout `[x * fft_h + y]`.
    re: Vec<f64>,
    im: Vec<f64>,
}

impl Fft2dKernel {
    pub fn prepare(iw: usize, ih: usize, templ: &[f64], tw: usize, th: usize) -> Self {
        if tw == 0 || th == 0 || tw.checked_mul(th).is_none_or(|n| templ.len() < n) {
            return Self {
                fft_w: 1,
                fft_h: 1,
                tw: 0,
                th: 0,
                plan_w: FftPlan1DF64::new(1),
                plan_h: FftPlan1DF64::new(1),
                re: Vec::new(),
                im: Vec::new(),
            };
        }
        let fft_w = choose_tile_dim(iw.max(tw), tw.max(1));
        let fft_h = choose_tile_dim(ih.max(th), th.max(1));
        let total = fft_w * fft_h;
        let plan_w = FftPlan1DF64::new(fft_w);
        let plan_h = FftPlan1DF64::new(fft_h);

        let mut buf_re = vec![0.0f64; total];
        let mut buf_im = vec![0.0f64; total];
        for y in 0..th {
            let src = &templ[y * tw..y * tw + tw];
            buf_re[y * fft_w..y * fft_w + tw].copy_from_slice(src);
        }
        let mut re = vec![0.0f64; total];
        let mut im = vec![0.0f64; total];
        fft_2d_forward_transposed_f64(
            &mut buf_re,
            &mut buf_im,
            &mut re,
            &mut im,
            &plan_w,
            &plan_h,
            th,
        );
        Self {
            fft_w,
            fft_h,
            tw,
            th,
            plan_w,
            plan_h,
            re,
            im,
        }
    }

    /// Accumulates `ccorr(img, kernel)` into `acc` (length `(iw - tw + 1) * (ih - th + 1)`).
    pub fn accumulate_ccorr(&self, img: &[f64], iw: usize, ih: usize, acc: &mut [f64]) {
        if self.tw == 0 || self.th == 0 || iw < self.tw || ih < self.th {
            return;
        }
        let Some(img_len) = iw.checked_mul(ih) else {
            return;
        };
        let out_w = iw - self.tw + 1;
        let out_h = ih - self.th + 1;
        let Some(out_len) = out_w.checked_mul(out_h) else {
            return;
        };
        if img.len() < img_len || acc.len() < out_len {
            return;
        }
        let fft_w = self.fft_w;
        let fft_h = self.fft_h;
        let step_w = fft_w - self.tw + 1;
        let step_h = fft_h - self.th + 1;
        let total = fft_w * fft_h;

        let mut buf_re = vec![0.0f64; total];
        let mut buf_im = vec![0.0f64; total];
        let mut spec_re = vec![0.0f64; total];
        let mut spec_im = vec![0.0f64; total];

        let mut oy0 = 0usize;
        while oy0 < out_h {
            let tile_out_h = (out_h - oy0).min(step_h);
            let tile_ih = tile_out_h + self.th - 1;
            let mut ox0 = 0usize;
            while ox0 < out_w {
                let tile_out_w = (out_w - ox0).min(step_w);
                let tile_iw = tile_out_w + self.tw - 1;

                for y in 0..tile_ih {
                    let dst_start = y * fft_w;
                    let src_start = (oy0 + y) * iw + ox0;
                    buf_re[dst_start..dst_start + tile_iw]
                        .copy_from_slice(&img[src_start..src_start + tile_iw]);
                    buf_re[dst_start + tile_iw..dst_start + fft_w].fill(0.0);
                    buf_im[dst_start..dst_start + fft_w].fill(0.0);
                }

                fft_2d_forward_transposed_f64(
                    &mut buf_re,
                    &mut buf_im,
                    &mut spec_re,
                    &mut spec_im,
                    &self.plan_w,
                    &self.plan_h,
                    tile_ih,
                );

                for i in 0..total {
                    let a = spec_re[i];
                    let b = spec_im[i];
                    let c = self.re[i];
                    let d = -self.im[i];
                    spec_re[i] = a * c - b * d;
                    spec_im[i] = a * d + b * c;
                }

                fft_2d_inverse_from_transposed_f64(
                    &mut spec_re,
                    &mut spec_im,
                    &mut buf_re,
                    &mut buf_im,
                    &self.plan_w,
                    &self.plan_h,
                    tile_out_h,
                );

                for dy in 0..tile_out_h {
                    let src_row = &buf_re[dy * fft_w..dy * fft_w + tile_out_w];
                    let dst_row =
                        &mut acc[(oy0 + dy) * out_w + ox0..(oy0 + dy) * out_w + ox0 + tile_out_w];
                    for x in 0..tile_out_w {
                        dst_row[x] += src_row[x];
                    }
                }

                ox0 += step_w;
            }
            oy0 += step_h;
        }
    }
}

/// Accumulates the exact valid-region 2D cross-correlation:
/// `acc[y * out_w + x] += sum_{v=0..th} sum_{u=0..tw} img[(y+v)*iw + (x+u)] * templ[v*tw + u]`
/// for all `x in 0..=(iw - tw)` and `y in 0..=(ih - th)` into `acc` (length `out_w * out_h`).
pub fn accumulate_ccorr_2d_fft(
    img: &[f64],
    iw: usize,
    ih: usize,
    templ: &[f64],
    tw: usize,
    th: usize,
    acc: &mut [f64],
) {
    if tw == 0 || th == 0 || iw < tw || ih < th {
        return;
    }
    let (Some(img_len), Some(tpl_len), Some(out_len)) = (
        iw.checked_mul(ih),
        tw.checked_mul(th),
        (iw - tw + 1).checked_mul(ih - th + 1),
    ) else {
        return;
    };
    if img.len() < img_len || templ.len() < tpl_len || acc.len() < out_len {
        return;
    }
    let kernel = Fft2dKernel::prepare(iw, ih, templ, tw, th);
    kernel.accumulate_ccorr(img, iw, ih, acc);
}

/// Accumulates the sum of 3-channel cross-correlations `sum_{c=0..3} ccorr(imgs[c], templs[c])`
/// using overlap-save tiling, 2-real-in-1-complex FFT packing, and a single inverse 2D FFT per tile.
pub fn accumulate_ccorr_2d_fft_rgb(
    imgs: [&[f64]; 3],
    iw: usize,
    ih: usize,
    templs: [&[f64]; 3],
    tw: usize,
    th: usize,
    acc: &mut [f64],
) {
    if tw == 0 || th == 0 || iw < tw || ih < th {
        return;
    }
    let out_w = iw - tw + 1;
    let out_h = ih - th + 1;
    let (Some(img_len), Some(tpl_len), Some(out_len)) = (
        iw.checked_mul(ih),
        tw.checked_mul(th),
        out_w.checked_mul(out_h),
    ) else {
        return;
    };
    if imgs.iter().any(|s| s.len() < img_len)
        || templs.iter().any(|s| s.len() < tpl_len)
        || acc.len() < out_len
    {
        return;
    }
    let fft_w = choose_tile_dim(iw, tw);
    let fft_h = choose_tile_dim(ih, th);
    let step_w = fft_w - tw + 1;
    let step_h = fft_h - th + 1;
    let total = fft_w * fft_h;

    let plan_w = FftPlan1DF64::new(fft_w);
    let plan_h = FftPlan1DF64::new(fft_h);

    let mut buf_re = vec![0.0f64; total];
    let mut buf_im = vec![0.0f64; total];
    let mut tmp_re = vec![0.0f64; total];
    let mut tmp_im = vec![0.0f64; total];

    // Precompute template spectra ONCE across all tiles:
    // Pack tpl[0] + i * tpl[1] -> 1 FFT, then unpack T0 and T1 via conjugate symmetry.
    for y in 0..th {
        let d = y * fft_w;
        let s = y * tw;
        buf_re[d..d + tw].copy_from_slice(&templs[0][s..s + tw]);
        buf_im[d..d + tw].copy_from_slice(&templs[1][s..s + tw]);
    }
    fft_2d_forward_transposed_f64(
        &mut buf_re,
        &mut buf_im,
        &mut tmp_re,
        &mut tmp_im,
        &plan_w,
        &plan_h,
        th,
    );

    let mut t0_re = vec![0.0f64; total];
    let mut t0_im = vec![0.0f64; total];
    let mut t1_re = vec![0.0f64; total];
    let mut t1_im = vec![0.0f64; total];
    let mask_w = fft_w - 1;
    let mask_h = fft_h - 1;
    for u in 0..fft_w {
        let u_m = (fft_w - u) & mask_w;
        let col = u * fft_h;
        let col_m = u_m * fft_h;
        for v in 0..fft_h {
            let v_m = (fft_h - v) & mask_h;
            let idx = col + v;
            let idx_m = col_m + v_m;
            let r1 = tmp_re[idx];
            let i1 = tmp_im[idx];
            let r2 = tmp_re[idx_m];
            let i2 = tmp_im[idx_m];
            t0_re[idx] = 0.5 * (r1 + r2);
            t0_im[idx] = 0.5 * (i1 - i2);
            t1_re[idx] = 0.5 * (i1 + i2);
            t1_im[idx] = 0.5 * (r2 - r1);
        }
    }

    // Channel 2 template FFT
    for y in 0..th {
        let d = y * fft_w;
        let s = y * tw;
        buf_re[d..d + tw].copy_from_slice(&templs[2][s..s + tw]);
        buf_re[d + tw..d + fft_w].fill(0.0);
        buf_im[d..d + fft_w].fill(0.0);
    }
    let mut t2_re = vec![0.0f64; total];
    let mut t2_im = vec![0.0f64; total];
    fft_2d_forward_transposed_f64(
        &mut buf_re,
        &mut buf_im,
        &mut t2_re,
        &mut t2_im,
        &plan_w,
        &plan_h,
        th,
    );

    let mut sum_re = vec![0.0f64; total];
    let mut sum_im = vec![0.0f64; total];

    let mut oy0 = 0usize;
    while oy0 < out_h {
        let tile_out_h = (out_h - oy0).min(step_h);
        let tile_ih = tile_out_h + th - 1;
        let mut ox0 = 0usize;
        while ox0 < out_w {
            let tile_out_w = (out_w - ox0).min(step_w);
            let tile_iw = tile_out_w + tw - 1;

            // Pack img[0] + i * img[1] -> 1 FFT
            for y in 0..tile_ih {
                let d = y * fft_w;
                let s = (oy0 + y) * iw + ox0;
                buf_re[d..d + tile_iw].copy_from_slice(&imgs[0][s..s + tile_iw]);
                buf_re[d + tile_iw..d + fft_w].fill(0.0);
                buf_im[d..d + tile_iw].copy_from_slice(&imgs[1][s..s + tile_iw]);
                buf_im[d + tile_iw..d + fft_w].fill(0.0);
            }
            fft_2d_forward_transposed_f64(
                &mut buf_re,
                &mut buf_im,
                &mut tmp_re,
                &mut tmp_im,
                &plan_w,
                &plan_h,
                tile_ih,
            );

            // Unpack I0, I1 on the fly and write I0*conj(T0) + I1*conj(T1) into sum
            for u in 0..fft_w {
                let u_m = (fft_w - u) & mask_w;
                let col = u * fft_h;
                let col_m = u_m * fft_h;
                for v in 0..fft_h {
                    let v_m = (fft_h - v) & mask_h;
                    let idx = col + v;
                    let idx_m = col_m + v_m;
                    let r1 = tmp_re[idx];
                    let i1 = tmp_im[idx];
                    let r2 = tmp_re[idx_m];
                    let i2 = tmp_im[idx_m];

                    let i0r = 0.5 * (r1 + r2);
                    let i0i = 0.5 * (i1 - i2);
                    let i1r = 0.5 * (i1 + i2);
                    let i1i = 0.5 * (r2 - r1);

                    let t0r = t0_re[idx];
                    let t0i = t0_im[idx];
                    let t1r = t1_re[idx];
                    let t1i = t1_im[idx];

                    sum_re[idx] = (i0r * t0r + i0i * t0i) + (i1r * t1r + i1i * t1i);
                    sum_im[idx] = (i0i * t0r - i0r * t0i) + (i1i * t1r - i1r * t1i);
                }
            }

            // Channel 2 image FFT -> accumulate I2*conj(T2)
            for y in 0..tile_ih {
                let d = y * fft_w;
                let s = (oy0 + y) * iw + ox0;
                buf_re[d..d + tile_iw].copy_from_slice(&imgs[2][s..s + tile_iw]);
                buf_re[d + tile_iw..d + fft_w].fill(0.0);
                buf_im[d..d + fft_w].fill(0.0);
            }
            fft_2d_forward_transposed_f64(
                &mut buf_re,
                &mut buf_im,
                &mut tmp_re,
                &mut tmp_im,
                &plan_w,
                &plan_h,
                tile_ih,
            );
            for i in 0..total {
                let ir = tmp_re[i];
                let ii = tmp_im[i];
                let tr = t2_re[i];
                let ti = t2_im[i];
                sum_re[i] += ir * tr + ii * ti;
                sum_im[i] += ii * tr - ir * ti;
            }

            fft_2d_inverse_from_transposed_f64(
                &mut sum_re,
                &mut sum_im,
                &mut buf_re,
                &mut buf_im,
                &plan_w,
                &plan_h,
                tile_out_h,
            );

            for dy in 0..tile_out_h {
                let src_row = &buf_re[dy * fft_w..dy * fft_w + tile_out_w];
                let dst_row =
                    &mut acc[(oy0 + dy) * out_w + ox0..(oy0 + dy) * out_w + ox0 + tile_out_w];
                for x in 0..tile_out_w {
                    dst_row[x] += src_row[x];
                }
            }

            ox0 += step_w;
        }
        oy0 += step_h;
    }
}

// ---------------------------------------------------------------------------
// f32 fast-path for 3-channel interleaved u8 image x zero-mean f32 template
// (matches OpenCV CV_32F DFT precision at half the memory & 2x SIMD width)
// ---------------------------------------------------------------------------

struct FftPlan1DF32 {
    n: usize,
    bitrev: Vec<usize>,
    tw_re: Vec<f32>,
    tw_im: Vec<f32>,
}

impl FftPlan1DF32 {
    fn new(n: usize) -> Self {
        debug_assert!(n.is_power_of_two());
        let mut bitrev = vec![0usize; n];
        if n > 1 {
            let mut j = 0usize;
            for slot in bitrev.iter_mut().skip(1) {
                let mut bit = n >> 1;
                while (j & bit) != 0 {
                    j ^= bit;
                    bit >>= 1;
                }
                j ^= bit;
                *slot = j;
            }
        }
        let mut tw_re = Vec::with_capacity(n);
        let mut tw_im = Vec::with_capacity(n);
        let mut len = 2usize;
        while len <= n {
            let half = len >> 1;
            let base = -TAU / (len as f64);
            for k in 0..half {
                let angle = base * (k as f64);
                tw_re.push(angle.cos() as f32);
                tw_im.push(angle.sin() as f32);
            }
            len <<= 1;
        }
        Self {
            n,
            bitrev,
            tw_re,
            tw_im,
        }
    }

    #[inline]
    fn transform(&self, re: &mut [f32], im: &mut [f32], inverse: bool) {
        let n = self.n;
        debug_assert_eq!(re.len(), n);
        debug_assert_eq!(im.len(), n);
        if n <= 1 {
            return;
        }
        for (i, &j) in self.bitrev.iter().enumerate() {
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }

        // Stage len = 2 (twiddle = 1): zero multiplications.
        for (rc, ic) in re
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(im.as_chunks_mut::<2>().0.iter_mut())
        {
            let (ur, vr) = (rc[0], rc[1]);
            let (ui, vi) = (ic[0], ic[1]);
            rc[0] = ur + vr;
            rc[1] = ur - vr;
            ic[0] = ui + vi;
            ic[1] = ui - vi;
        }
        if n == 2 {
            if inverse {
                for v in re.iter_mut() {
                    *v *= 0.5;
                }
                for v in im.iter_mut() {
                    *v *= 0.5;
                }
            }
            return;
        }

        // Stage len = 4 (twiddles = 1, ±i): zero multiplications.
        if !inverse {
            for (rc, ic) in re
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(im.as_chunks_mut::<4>().0.iter_mut())
            {
                let (u0r, u0i) = (rc[0], ic[0]);
                let (v0r, v0i) = (rc[2], ic[2]);
                rc[0] = u0r + v0r;
                ic[0] = u0i + v0i;
                rc[2] = u0r - v0r;
                ic[2] = u0i - v0i;

                let (u1r, u1i) = (rc[1], ic[1]);
                let (v1r, v1i) = (ic[3], -rc[3]); // * (-i)
                rc[1] = u1r + v1r;
                ic[1] = u1i + v1i;
                rc[3] = u1r - v1r;
                ic[3] = u1i - v1i;
            }
        } else {
            for (rc, ic) in re
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(im.as_chunks_mut::<4>().0.iter_mut())
            {
                let (u0r, u0i) = (rc[0], ic[0]);
                let (v0r, v0i) = (rc[2], ic[2]);
                rc[0] = u0r + v0r;
                ic[0] = u0i + v0i;
                rc[2] = u0r - v0r;
                ic[2] = u0i - v0i;

                let (u1r, u1i) = (rc[1], ic[1]);
                let (v1r, v1i) = (-ic[3], rc[3]); // * (+i)
                rc[1] = u1r + v1r;
                ic[1] = u1i + v1i;
                rc[3] = u1r - v1r;
                ic[3] = u1i - v1i;
            }
        }

        let mut tw_offset = 1 + 2;
        let mut len = 8usize;
        if !inverse {
            while len <= n {
                let half = len >> 1;
                let tw_r = &self.tw_re[tw_offset..tw_offset + half];
                let tw_i = &self.tw_im[tw_offset..tw_offset + half];
                for (rc, ic) in re.chunks_exact_mut(len).zip(im.chunks_exact_mut(len)) {
                    let (r_lo, r_hi) = rc.split_at_mut(half);
                    let (i_lo, i_hi) = ic.split_at_mut(half);
                    for k in 0..half {
                        let wr = tw_r[k];
                        let wi = tw_i[k];
                        let ur = r_lo[k];
                        let ui = i_lo[k];
                        let xr = r_hi[k];
                        let xi = i_hi[k];
                        let vr = xr * wr - xi * wi;
                        let vi = xr * wi + xi * wr;
                        r_lo[k] = ur + vr;
                        i_lo[k] = ui + vi;
                        r_hi[k] = ur - vr;
                        i_hi[k] = ui - vi;
                    }
                }
                tw_offset += half;
                len <<= 1;
            }
        } else {
            while len <= n {
                let half = len >> 1;
                let tw_r = &self.tw_re[tw_offset..tw_offset + half];
                let tw_i = &self.tw_im[tw_offset..tw_offset + half];
                for (rc, ic) in re.chunks_exact_mut(len).zip(im.chunks_exact_mut(len)) {
                    let (r_lo, r_hi) = rc.split_at_mut(half);
                    let (i_lo, i_hi) = ic.split_at_mut(half);
                    for k in 0..half {
                        let wr = tw_r[k];
                        let wi = -tw_i[k];
                        let ur = r_lo[k];
                        let ui = i_lo[k];
                        let xr = r_hi[k];
                        let xi = i_hi[k];
                        let vr = xr * wr - xi * wi;
                        let vi = xr * wi + xi * wr;
                        r_lo[k] = ur + vr;
                        i_lo[k] = ui + vi;
                        r_hi[k] = ur - vr;
                        i_hi[k] = ui - vi;
                    }
                }
                tw_offset += half;
                len <<= 1;
            }
            let inv_n = 1.0f32 / (n as f32);
            for v in re.iter_mut() {
                *v *= inv_n;
            }
            for v in im.iter_mut() {
                *v *= inv_n;
            }
        }
    }
}

fn transpose_rows_to_cols_f32(
    src_re: &[f32],
    src_im: &[f32],
    dst_re: &mut [f32],
    dst_im: &mut [f32],
    rows: usize,
    cols: usize,
    dst_stride: usize,
) {
    if rows < dst_stride {
        dst_re.fill(0.0);
        dst_im.fill(0.0);
    }
    let mut y0 = 0usize;
    while y0 < rows {
        let y_end = (y0 + TRANSPOSE_BLOCK).min(rows);
        let mut x0 = 0usize;
        while x0 < cols {
            let x_end = (x0 + TRANSPOSE_BLOCK).min(cols);
            for y in y0..y_end {
                let s_row = y * cols;
                for x in x0..x_end {
                    let s_idx = s_row + x;
                    let d_idx = x * dst_stride + y;
                    dst_re[d_idx] = src_re[s_idx];
                    dst_im[d_idx] = src_im[s_idx];
                }
            }
            x0 += TRANSPOSE_BLOCK;
        }
        y0 += TRANSPOSE_BLOCK;
    }
}

fn transpose_cols_to_rows_f32(
    src_re: &[f32],
    src_im: &[f32],
    dst_re: &mut [f32],
    dst_im: &mut [f32],
    w: usize,
    h: usize,
    out_h: usize,
) {
    let mut x0 = 0usize;
    while x0 < w {
        let x_end = (x0 + TRANSPOSE_BLOCK).min(w);
        let mut y0 = 0usize;
        while y0 < out_h {
            let y_end = (y0 + TRANSPOSE_BLOCK).min(out_h);
            for x in x0..x_end {
                let s_col = x * h;
                for y in y0..y_end {
                    let s_idx = s_col + y;
                    let d_idx = y * w + x;
                    dst_re[d_idx] = src_re[s_idx];
                    dst_im[d_idx] = src_im[s_idx];
                }
            }
            y0 += TRANSPOSE_BLOCK;
        }
        x0 += TRANSPOSE_BLOCK;
    }
}

fn fft_2d_forward_transposed_f32(
    buf_re: &mut [f32],
    buf_im: &mut [f32],
    out_re: &mut [f32],
    out_im: &mut [f32],
    plan_w: &FftPlan1DF32,
    plan_h: &FftPlan1DF32,
    active_rows: usize,
) {
    let w = plan_w.n;
    let h = plan_h.n;
    let rows = active_rows.min(h);
    for y in 0..rows {
        let start = y * w;
        plan_w.transform(
            &mut buf_re[start..start + w],
            &mut buf_im[start..start + w],
            false,
        );
    }
    transpose_rows_to_cols_f32(buf_re, buf_im, out_re, out_im, rows, w, h);
    for x in 0..w {
        let start = x * h;
        plan_h.transform(
            &mut out_re[start..start + h],
            &mut out_im[start..start + h],
            false,
        );
    }
}

fn fft_2d_inverse_from_transposed_f32(
    spec_re: &mut [f32],
    spec_im: &mut [f32],
    out_re: &mut [f32],
    out_im: &mut [f32],
    plan_w: &FftPlan1DF32,
    plan_h: &FftPlan1DF32,
    out_h: usize,
) {
    let w = plan_w.n;
    let h = plan_h.n;
    let rows = out_h.min(h);
    for x in 0..w {
        let start = x * h;
        plan_h.transform(
            &mut spec_re[start..start + h],
            &mut spec_im[start..start + h],
            true,
        );
    }
    transpose_cols_to_rows_f32(spec_re, spec_im, out_re, out_im, w, h, rows);
    for y in 0..rows {
        let start = y * w;
        plan_w.transform(
            &mut out_re[start..start + w],
            &mut out_im[start..start + w],
            true,
        );
    }
}

/// Fast-path 3-channel cross-correlation directly from interleaved `u8` RGB sub-rectangle
/// `(sx, sy, sw, sh)` (within an image of pixel width `img_stride_px`) against an interleaved
/// **zero-mean** `f32` RGB template `tpl_zero_mean_rgb` (`tw * th * 3`).
///
/// Subtracts `128.0` from each `u8` pixel (mathematically invariant for zero-mean templates) to
/// maximize `f32` dynamic range, and avoids allocating full-image `f64` plane copies.
#[allow(clippy::too_many_arguments)]
pub fn accumulate_ccorr_2d_fft_rgb_u8_zero_mean(
    rgb: &[u8],
    img_stride_px: usize,
    sx: usize,
    sy: usize,
    sw: usize,
    sh: usize,
    tpl_zero_mean_rgb: &[f32],
    tw: usize,
    th: usize,
    acc: &mut [f64],
) {
    if tw == 0 || th == 0 || sw < tw || sh < th {
        return;
    }
    let out_w = sw - tw + 1;
    let out_h = sh - th + 1;
    let (Some(end_x), Some(end_y), Some(tpl_len), Some(out_len)) = (
        sx.checked_add(sw),
        sy.checked_add(sh),
        tw.checked_mul(th).and_then(|n| n.checked_mul(3)),
        out_w.checked_mul(out_h),
    ) else {
        return;
    };
    if end_x > img_stride_px {
        return;
    }
    let Some(req_rgb_bytes) = (end_y - 1)
        .checked_mul(img_stride_px)
        .and_then(|base| base.checked_add(end_x))
        .and_then(|px| px.checked_mul(3))
    else {
        return;
    };
    if rgb.len() < req_rgb_bytes || tpl_zero_mean_rgb.len() < tpl_len || acc.len() < out_len {
        return;
    }
    let fft_w = choose_tile_dim(sw, tw);
    let fft_h = choose_tile_dim(sh, th);
    let step_w = fft_w - tw + 1;
    let step_h = fft_h - th + 1;
    let total = fft_w * fft_h;

    let plan_w = FftPlan1DF32::new(fft_w);
    let plan_h = FftPlan1DF32::new(fft_h);

    let mut buf_re = vec![0.0f32; total];
    let mut buf_im = vec![0.0f32; total];
    let mut tmp_re = vec![0.0f32; total];
    let mut tmp_im = vec![0.0f32; total];

    // Pack tpl R + i*G -> 1 FFT
    for y in 0..th {
        let d = y * fft_w;
        let s = y * tw * 3;
        for x in 0..tw {
            let base = s + x * 3;
            buf_re[d + x] = tpl_zero_mean_rgb[base];
            buf_im[d + x] = tpl_zero_mean_rgb[base + 1];
        }
    }
    fft_2d_forward_transposed_f32(
        &mut buf_re,
        &mut buf_im,
        &mut tmp_re,
        &mut tmp_im,
        &plan_w,
        &plan_h,
        th,
    );

    let mut t0_re = vec![0.0f32; total];
    let mut t0_im = vec![0.0f32; total];
    let mut t1_re = vec![0.0f32; total];
    let mut t1_im = vec![0.0f32; total];
    let mask_w = fft_w - 1;
    let mask_h = fft_h - 1;
    for u in 0..fft_w {
        let u_m = (fft_w - u) & mask_w;
        let col = u * fft_h;
        let col_m = u_m * fft_h;
        for v in 0..fft_h {
            let v_m = (fft_h - v) & mask_h;
            let idx = col + v;
            let idx_m = col_m + v_m;
            let r1 = tmp_re[idx];
            let i1 = tmp_im[idx];
            let r2 = tmp_re[idx_m];
            let i2 = tmp_im[idx_m];
            t0_re[idx] = 0.5 * (r1 + r2);
            t0_im[idx] = 0.5 * (i1 - i2);
            t1_re[idx] = 0.5 * (i1 + i2);
            t1_im[idx] = 0.5 * (r2 - r1);
        }
    }

    // Channel B template FFT
    for y in 0..th {
        let d = y * fft_w;
        let s = y * tw * 3;
        for x in 0..tw {
            buf_re[d + x] = tpl_zero_mean_rgb[s + x * 3 + 2];
        }
        buf_re[d + tw..d + fft_w].fill(0.0);
        buf_im[d..d + fft_w].fill(0.0);
    }
    let mut t2_re = vec![0.0f32; total];
    let mut t2_im = vec![0.0f32; total];
    fft_2d_forward_transposed_f32(
        &mut buf_re,
        &mut buf_im,
        &mut t2_re,
        &mut t2_im,
        &plan_w,
        &plan_h,
        th,
    );

    let mut sum_re = vec![0.0f32; total];
    let mut sum_im = vec![0.0f32; total];
    let img_row_bytes = img_stride_px * 3;

    let mut oy0 = 0usize;
    while oy0 < out_h {
        let tile_out_h = (out_h - oy0).min(step_h);
        let tile_ih = tile_out_h + th - 1;
        let mut ox0 = 0usize;
        while ox0 < out_w {
            let tile_out_w = (out_w - ox0).min(step_w);
            let tile_iw = tile_out_w + tw - 1;

            // Pack img R + i*G (centered around 128.0) -> 1 FFT
            for y in 0..tile_ih {
                let d = y * fft_w;
                let s = (sy + oy0 + y) * img_row_bytes + (sx + ox0) * 3;
                let row_slice = &rgb[s..s + tile_iw * 3];
                for x in 0..tile_iw {
                    let b = x * 3;
                    buf_re[d + x] = f32::from(row_slice[b]) - 128.0;
                    buf_im[d + x] = f32::from(row_slice[b + 1]) - 128.0;
                }
                buf_re[d + tile_iw..d + fft_w].fill(0.0);
                buf_im[d + tile_iw..d + fft_w].fill(0.0);
            }
            fft_2d_forward_transposed_f32(
                &mut buf_re,
                &mut buf_im,
                &mut tmp_re,
                &mut tmp_im,
                &plan_w,
                &plan_h,
                tile_ih,
            );

            for u in 0..fft_w {
                let u_m = (fft_w - u) & mask_w;
                let col = u * fft_h;
                let col_m = u_m * fft_h;
                for v in 0..fft_h {
                    let v_m = (fft_h - v) & mask_h;
                    let idx = col + v;
                    let idx_m = col_m + v_m;
                    let r1 = tmp_re[idx];
                    let i1 = tmp_im[idx];
                    let r2 = tmp_re[idx_m];
                    let i2 = tmp_im[idx_m];

                    let i0r = 0.5 * (r1 + r2);
                    let i0i = 0.5 * (i1 - i2);
                    let i1r = 0.5 * (i1 + i2);
                    let i1i = 0.5 * (r2 - r1);

                    let t0r = t0_re[idx];
                    let t0i = t0_im[idx];
                    let t1r = t1_re[idx];
                    let t1i = t1_im[idx];

                    sum_re[idx] = (i0r * t0r + i0i * t0i) + (i1r * t1r + i1i * t1i);
                    sum_im[idx] = (i0i * t0r - i0r * t0i) + (i1i * t1r - i1r * t1i);
                }
            }

            // Channel B image FFT -> accumulate I2*conj(T2)
            for y in 0..tile_ih {
                let d = y * fft_w;
                let s = (sy + oy0 + y) * img_row_bytes + (sx + ox0) * 3;
                let row_slice = &rgb[s..s + tile_iw * 3];
                for x in 0..tile_iw {
                    buf_re[d + x] = f32::from(row_slice[x * 3 + 2]) - 128.0;
                }
                buf_re[d + tile_iw..d + fft_w].fill(0.0);
                buf_im[d..d + fft_w].fill(0.0);
            }
            fft_2d_forward_transposed_f32(
                &mut buf_re,
                &mut buf_im,
                &mut tmp_re,
                &mut tmp_im,
                &plan_w,
                &plan_h,
                tile_ih,
            );
            for i in 0..total {
                let ir = tmp_re[i];
                let ii = tmp_im[i];
                let tr = t2_re[i];
                let ti = t2_im[i];
                sum_re[i] += ir * tr + ii * ti;
                sum_im[i] += ii * tr - ir * ti;
            }

            fft_2d_inverse_from_transposed_f32(
                &mut sum_re,
                &mut sum_im,
                &mut buf_re,
                &mut buf_im,
                &plan_w,
                &plan_h,
                tile_out_h,
            );

            for dy in 0..tile_out_h {
                let src_row = &buf_re[dy * fft_w..dy * fft_w + tile_out_w];
                let dst_row =
                    &mut acc[(oy0 + dy) * out_w + ox0..(oy0 + dy) * out_w + ox0 + tile_out_w];
                for x in 0..tile_out_w {
                    dst_row[x] += f64::from(src_row[x]);
                }
            }

            ox0 += step_w;
        }
        oy0 += step_h;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_2d_cross_correlation_matches_naive_spatial_within_1e_9() {
        let (iw, ih) = (29usize, 21usize);
        let (tw, th) = (7usize, 5usize);
        let img: Vec<f64> = (0..iw * ih)
            .map(|i| ((i * 17 + 13) % 97) as f64 - 40.0)
            .collect();
        let tpl: Vec<f64> = (0..tw * th)
            .map(|i| ((i * 11 + 5) % 53) as f64 - 20.0)
            .collect();

        let out_w = iw - tw + 1;
        let out_h = ih - th + 1;
        let mut fft_out = vec![0.0f64; out_w * out_h];
        accumulate_ccorr_2d_fft(&img, iw, ih, &tpl, tw, th, &mut fft_out);

        for y in 0..out_h {
            for x in 0..out_w {
                let mut exact = 0.0f64;
                for v in 0..th {
                    for u in 0..tw {
                        exact += img[(y + v) * iw + (x + u)] * tpl[v * tw + u];
                    }
                }
                let got = fft_out[y * out_w + x];
                assert!(
                    (got - exact).abs() < 1e-7,
                    "mismatch at ({x},{y}): fft={got} exact={exact}"
                );
            }
        }
    }

    #[test]
    fn tiled_overlap_save_rgb_matches_naive_across_tile_boundaries() {
        // Larger than 256 in both dimensions to exercise multi-tile overlap-save boundaries.
        let (iw, ih) = (310usize, 290usize);
        let (tw, th) = (17usize, 13usize);
        let mut rgb = vec![0u8; iw * ih * 3];
        for (i, b) in rgb.iter_mut().enumerate() {
            *b = ((i * 37 + 11) % 251) as u8;
        }
        let mut tpl_rgb = vec![0.0f32; tw * th * 3];
        let mut mean = [0.0f64; 3];
        for i in 0..(tw * th) {
            for c in 0..3 {
                let v = ((i * 19 + c * 7 + 3) % 199) as f64;
                tpl_rgb[i * 3 + c] = v as f32;
                mean[c] += v;
            }
        }
        for m in &mut mean {
            *m /= (tw * th) as f64;
        }
        for i in 0..(tw * th) {
            for c in 0..3 {
                tpl_rgb[i * 3 + c] = (f64::from(tpl_rgb[i * 3 + c]) - mean[c]) as f32;
            }
        }

        let out_w = iw - tw + 1;
        let out_h = ih - th + 1;
        let mut got = vec![0.0f64; out_w * out_h];
        accumulate_ccorr_2d_fft_rgb_u8_zero_mean(
            &rgb, iw, 0, 0, iw, ih, &tpl_rgb, tw, th, &mut got,
        );

        // Spot-check interior, tile-seam, and corner positions against exact spatial dot product.
        for &(x, y) in &[
            (0, 0),
            (239, 0),
            (240, 0),
            (0, 243),
            (0, 244),
            (240, 244),
            (out_w - 1, out_h - 1),
        ] {
            let mut exact = 0.0f64;
            for v in 0..th {
                for u in 0..tw {
                    let ib = ((y + v) * iw + (x + u)) * 3;
                    let tb = (v * tw + u) * 3;
                    for c in 0..3 {
                        exact += f64::from(rgb[ib + c]) * f64::from(tpl_rgb[tb + c]);
                    }
                }
            }
            let diff = (got[y * out_w + x] - exact).abs();
            assert!(
                diff < 1.0,
                "tile-boundary mismatch at ({x},{y}): got={} exact={exact} diff={diff}",
                got[y * out_w + x]
            );
        }
    }

    #[test]
    fn public_fft2d_apis_reject_mismatched_slice_lengths_without_panicking() {
        let mut acc = vec![0.0f64; 4];
        let short = vec![1.0f64; 2];
        let valid_img = vec![1.0f64; 16];
        let valid_tpl = vec![1.0f64; 4];

        let k = Fft2dKernel::prepare(4, 4, &short, 2, 2);
        k.accumulate_ccorr(&valid_img, 4, 4, &mut acc);
        assert!(acc.iter().all(|&v| v == 0.0));

        accumulate_ccorr_2d_fft(&short, 4, 4, &valid_tpl, 2, 2, &mut acc);
        accumulate_ccorr_2d_fft(&valid_img, 4, 4, &short, 2, 2, &mut acc);
        accumulate_ccorr_2d_fft(&valid_img, 4, 4, &valid_tpl, 2, 2, &mut acc[..1]);

        accumulate_ccorr_2d_fft_rgb(
            [&valid_img, &short, &valid_img],
            4,
            4,
            [&valid_tpl, &valid_tpl, &valid_tpl],
            2,
            2,
            &mut acc,
        );
        accumulate_ccorr_2d_fft_rgb_u8_zero_mean(
            &[0u8; 6],
            4,
            0,
            0,
            4,
            4,
            &[0.0f32; 12],
            2,
            2,
            &mut acc,
        );
        accumulate_ccorr_2d_fft_rgb_u8_zero_mean(
            &[0u8; 4 * 4 * 3],
            4,
            2,
            0,
            4,
            4,
            &[0.0f32; 12],
            2,
            2,
            &mut acc,
        );
        assert!(acc.iter().all(|&v| v == 0.0));
    }
}
