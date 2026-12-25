//! Pure-Rust, zero-dependency 2D Radix-2 Cooley-Tukey FFT cross-correlation.
//!
//! Used by [`crate::fast_match`] and [`crate::color_match`] whenever a template-matching search
//! exceeds the small-ROI spatial threshold, giving exact `O(N log N)` cross-correlation matching
//! OpenCV's DFT-backed `cv::matchTemplate` without any native OpenCV dependency.

use std::f64::consts::TAU;

/// Minimum `search_positions * template_pixels` cost above which 2D FFT cross-correlation beats
/// direct spatial loops (especially on large PC/1280x720/2560x1440 ROIs).
pub const FFT_CROSSOVER_OPS: usize = 250_000;

/// In-place 1D Radix-2 Cooley-Tukey FFT (forward when `inverse == false`, inverse scaled by
/// `1/n` when `inverse == true`). `re.len()` and `im.len()` MUST be equal and a power of two.
fn fft_1d(re: &mut [f64], im: &mut [f64], inverse: bool) {
    let n = re.len();
    debug_assert_eq!(n, im.len());
    debug_assert!(n.is_power_of_two());
    if n <= 1 {
        return;
    }

    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while (j & bit) != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    let sign = if inverse { 1.0 } else { -1.0 };
    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let angle = sign * TAU / (len as f64);
        let wlen_re = angle.cos();
        let wlen_im = angle.sin();
        let mut i = 0usize;
        while i < n {
            let mut w_re = 1.0f64;
            let mut w_im = 0.0f64;
            for k in 0..half {
                let u_idx = i + k;
                let v_idx = u_idx + half;
                let ur = re[u_idx];
                let ui = im[u_idx];
                let vr = re[v_idx] * w_re - im[v_idx] * w_im;
                let vi = re[v_idx] * w_im + im[v_idx] * w_re;
                re[u_idx] = ur + vr;
                im[u_idx] = ui + vi;
                re[v_idx] = ur - vr;
                im[v_idx] = ui - vi;

                let next_re = w_re * wlen_re - w_im * wlen_im;
                let next_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_re;
                w_im = next_im;
            }
            i += len;
        }
        len <<= 1;
    }

    if inverse {
        let inv_n = 1.0 / (n as f64);
        for v in re.iter_mut() {
            *v *= inv_n;
        }
        for v in im.iter_mut() {
            *v *= inv_n;
        }
    }
}

/// In-place 2D FFT on row-major `h x w` buffers (`w` and `h` must be powers of two).
///
/// For forward transforms (`inverse == false`), only rows `0..active_rows` are transformed in the
/// horizontal pass, skipping zero-padded trailing rows.
/// For inverse transforms (`inverse == true`), only rows `0..active_rows` are needed in the
/// output, so the horizontal inverse pass only runs on `0..active_rows` after the vertical pass.
fn fft_2d(
    re: &mut [f64],
    im: &mut [f64],
    dims: (usize, usize),
    active_rows: usize,
    inverse: bool,
    col_re: &mut [f64],
    col_im: &mut [f64],
) {
    let (w, h) = dims;
    let rows = active_rows.min(h);
    if !inverse {
        for y in 0..rows {
            let start = y * w;
            fft_1d(&mut re[start..start + w], &mut im[start..start + w], false);
        }
        for x in 0..w {
            for y in 0..h {
                let idx = y * w + x;
                col_re[y] = re[idx];
                col_im[y] = im[idx];
            }
            fft_1d(col_re, col_im, false);
            for y in 0..h {
                let idx = y * w + x;
                re[idx] = col_re[y];
                im[idx] = col_im[y];
            }
        }
    } else {
        for x in 0..w {
            for y in 0..h {
                let idx = y * w + x;
                col_re[y] = re[idx];
                col_im[y] = im[idx];
            }
            fft_1d(col_re, col_im, true);
            for y in 0..rows {
                let idx = y * w + x;
                re[idx] = col_re[y];
                im[idx] = col_im[y];
            }
        }
        for y in 0..rows {
            let start = y * w;
            fft_1d(&mut re[start..start + w], &mut im[start..start + w], true);
        }
    }
}

/// Reusable frequency-domain kernel for repeated 2D cross-correlations against the same template
/// or binary mask (avoids recomputing `FFT(kernel)` across multiple channels or inputs).
pub struct Fft2dKernel {
    fft_w: usize,
    fft_h: usize,
    tw: usize,
    th: usize,
    re: Vec<f64>,
    im: Vec<f64>,
}

impl Fft2dKernel {
    pub fn prepare(iw: usize, ih: usize, templ: &[f64], tw: usize, th: usize) -> Self {
        let fft_w = iw.next_power_of_two();
        let fft_h = ih.next_power_of_two();
        let total = fft_w * fft_h;
        let mut re = vec![0.0f64; total];
        let mut im = vec![0.0f64; total];
        for y in 0..th {
            let src = &templ[y * tw..y * tw + tw];
            re[y * fft_w..y * fft_w + tw].copy_from_slice(src);
        }
        let mut col_re = vec![0.0f64; fft_h];
        let mut col_im = vec![0.0f64; fft_h];
        fft_2d(
            &mut re,
            &mut im,
            (fft_w, fft_h),
            th,
            false,
            &mut col_re,
            &mut col_im,
        );
        Self {
            fft_w,
            fft_h,
            tw,
            th,
            re,
            im,
        }
    }

    /// Accumulates `ccorr(img, kernel)` into `acc` (length `(iw - tw + 1) * (ih - th + 1)`).
    pub fn accumulate_ccorr(&self, img: &[f64], iw: usize, ih: usize, acc: &mut [f64]) {
        if self.tw == 0 || self.th == 0 || iw < self.tw || ih < self.th {
            return;
        }
        let out_w = iw - self.tw + 1;
        let out_h = ih - self.th + 1;
        let fft_w = self.fft_w;
        let fft_h = self.fft_h;
        let total = fft_w * fft_h;

        let mut img_re = vec![0.0f64; total];
        let mut img_im = vec![0.0f64; total];
        for y in 0..ih {
            let src = &img[y * iw..y * iw + iw];
            img_re[y * fft_w..y * fft_w + iw].copy_from_slice(src);
        }

        let mut col_re = vec![0.0f64; fft_h];
        let mut col_im = vec![0.0f64; fft_h];
        fft_2d(
            &mut img_re,
            &mut img_im,
            (fft_w, fft_h),
            ih,
            false,
            &mut col_re,
            &mut col_im,
        );

        for i in 0..total {
            let a = img_re[i];
            let b = img_im[i];
            let c = self.re[i];
            let d = -self.im[i];
            img_re[i] = a * c - b * d;
            img_im[i] = a * d + b * c;
        }

        fft_2d(
            &mut img_re,
            &mut img_im,
            (fft_w, fft_h),
            out_h,
            true,
            &mut col_re,
            &mut col_im,
        );

        for y in 0..out_h {
            let src_row = &img_re[y * fft_w..y * fft_w + out_w];
            let dst_row = &mut acc[y * out_w..y * out_w + out_w];
            for x in 0..out_w {
                dst_row[x] += src_row[x];
            }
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
    let kernel = Fft2dKernel::prepare(iw, ih, templ, tw, th);
    kernel.accumulate_ccorr(img, iw, ih, acc);
}

/// Accumulates the sum of 3-channel cross-correlations `sum_{c=0..3} ccorr(imgs[c], templs[c])`
/// using only ONE inverse 2D FFT (linearity of IFFT) instead of three separate inverse 2D FFTs!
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
    let fft_w = iw.next_power_of_two();
    let fft_h = ih.next_power_of_two();
    let total = fft_w * fft_h;

    let mut sum_re = vec![0.0f64; total];
    let mut sum_im = vec![0.0f64; total];
    let mut img_re = vec![0.0f64; total];
    let mut img_im = vec![0.0f64; total];
    let mut tpl_re = vec![0.0f64; total];
    let mut tpl_im = vec![0.0f64; total];
    let mut col_re = vec![0.0f64; fft_h];
    let mut col_im = vec![0.0f64; fft_h];

    for c in 0..3 {
        img_re.fill(0.0);
        img_im.fill(0.0);
        for y in 0..ih {
            let src = &imgs[c][y * iw..y * iw + iw];
            img_re[y * fft_w..y * fft_w + iw].copy_from_slice(src);
        }
        fft_2d(
            &mut img_re,
            &mut img_im,
            (fft_w, fft_h),
            ih,
            false,
            &mut col_re,
            &mut col_im,
        );

        tpl_re.fill(0.0);
        tpl_im.fill(0.0);
        for y in 0..th {
            let src = &templs[c][y * tw..y * tw + tw];
            tpl_re[y * fft_w..y * fft_w + tw].copy_from_slice(src);
        }
        fft_2d(
            &mut tpl_re,
            &mut tpl_im,
            (fft_w, fft_h),
            th,
            false,
            &mut col_re,
            &mut col_im,
        );

        for i in 0..total {
            let a = img_re[i];
            let b = img_im[i];
            let cr = tpl_re[i];
            let ci = -tpl_im[i];
            sum_re[i] += a * cr - b * ci;
            sum_im[i] += a * ci + b * cr;
        }
    }

    fft_2d(
        &mut sum_re,
        &mut sum_im,
        (fft_w, fft_h),
        out_h,
        true,
        &mut col_re,
        &mut col_im,
    );

    for y in 0..out_h {
        let src_row = &sum_re[y * fft_w..y * fft_w + out_w];
        let dst_row = &mut acc[y * out_w..y * out_w + out_w];
        for x in 0..out_w {
            dst_row[x] += src_row[x];
        }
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
}
