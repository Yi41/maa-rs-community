//! Pure-Rust template matching (`TM_CCOEFF_NORMED`, `RGBCount`, `HSVCount`, masked ZNCC),
//! with an optional `opencv-oracle` feature for OpenCV parity verification.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, OnceLock, RwLock};

use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
#[cfg(feature = "opencv-oracle")]
use opencv::core::{self, Mat, Scalar, CV_8UC3};
#[cfg(feature = "opencv-oracle")]
use opencv::imgproc;
#[cfg(feature = "opencv-oracle")]
use opencv::prelude::*;

#[derive(Debug)]
pub struct TemplateData {
    pub name: String,
    pub width: i32,
    pub height: i32,
    /// Interleaved BGR bytes (3 channels, row-major).
    pub bgr: Vec<u8>,
    /// Lazily-cached zero-mean RGB template for the pure-Rust ZNCC fast path.
    prepared_rgb: OnceLock<Option<crate::fast_match::PreparedRgbTemplate>>,
}

impl Clone for TemplateData {
    fn clone(&self) -> Self {
        let prepared_rgb = OnceLock::new();
        if let Some(cached) = self.prepared_rgb.get() {
            let _ = prepared_rgb.set(cached.clone());
        }
        Self {
            name: self.name.clone(),
            width: self.width,
            height: self.height,
            bgr: self.bgr.clone(),
            prepared_rgb,
        }
    }
}

impl TemplateData {
    pub fn from_bgr(name: impl Into<String>, width: i32, height: i32, bgr: Vec<u8>) -> Self {
        Self {
            name: name.into(),
            width,
            height,
            bgr,
            prepared_rgb: OnceLock::new(),
        }
    }

    pub fn from_png(path: &Path) -> Result<Self, MaaError> {
        let img = image::open(path)
            .map_err(|e| {
                MaaError::new(
                    MaaCode::VisionError,
                    format!("cannot decode template {}: {e}", path.display()),
                )
            })?
            .to_rgb8();
        let (w, h) = img.dimensions();
        Ok(Self::from_bgr(
            path.file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| path.display().to_string()),
            w as i32,
            h as i32,
            rgb_to_bgr(img.as_raw()),
        ))
    }

    pub fn from_rgb(name: impl Into<String>, width: u32, height: u32, rgb: &[u8]) -> Self {
        Self::from_bgr(name, width as i32, height as i32, rgb_to_bgr(rgb))
    }

    /// Returns `true` when `width > 0`, `height > 0`, and `bgr.len() == width * height * 3`
    /// without signed `i32` or `usize` multiplication overflow.
    pub fn has_valid_bgr_len(&self) -> bool {
        if self.width <= 0 || self.height <= 0 {
            return false;
        }
        (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|px| px.checked_mul(3))
            .is_some_and(|expected| self.bgr.len() == expected)
    }

    /// Returns the lazily cached [`crate::fast_match::PreparedRgbTemplate`] for this template,
    /// computing mean/zero-mean/energy at most once per `TemplateData` instance.
    pub fn prepared_rgb(&self) -> Option<&crate::fast_match::PreparedRgbTemplate> {
        if self.width <= 0 || self.height <= 0 {
            return None;
        }
        self.prepared_rgb
            .get_or_init(|| {
                crate::fast_match::PreparedRgbTemplate::from_bgr(
                    self.width as u32,
                    self.height as u32,
                    &self.bgr,
                )
            })
            .as_ref()
    }
}

#[cfg(feature = "opencv-oracle")]
fn vision_err(e: impl std::fmt::Display) -> MaaError {
    MaaError::new(MaaCode::VisionError, format!("opencv error: {e}"))
}

fn rgb_to_bgr(rgb: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgb.len());
    let (pixels, _) = rgb.as_chunks::<3>();
    for px in pixels {
        out.push(px[2]);
        out.push(px[1]);
        out.push(px[0]);
    }
    out
}

/// Convert only the `region` sub-rectangle of an RGBA `Frame` directly into a continuous
/// `CV_8UC3` BGR OpenCV `Mat`, avoiding full-frame RGBA->BGR allocation and `Mat::roi` copies.
#[cfg(feature = "opencv-oracle")]
fn roi_rgba_to_bgr_mat(frame: &Frame, region: Rect) -> Result<Mat, MaaError> {
    if region.x < 0
        || region.y < 0
        || region.w <= 0
        || region.h <= 0
        || (region.x as u32) + (region.w as u32) > frame.width
        || (region.y as u32) + (region.h as u32) > frame.height
    {
        return Err(MaaError::new(
            MaaCode::VisionError,
            format!(
                "roi {:?} out of bounds for frame {}x{}",
                region, frame.width, frame.height
            ),
        ));
    }
    let mut m = Mat::new_rows_cols_with_default(region.h, region.w, CV_8UC3, Scalar::all(0.0))
        .map_err(vision_err)?;
    let dst = m.data_bytes_mut().map_err(vision_err)?;
    let fw = frame.width as usize;
    let rx = region.x as usize;
    let ry = region.y as usize;
    let rw = region.w as usize;
    let rh = region.h as usize;
    let expected = rw * rh * 3;
    if dst.len() != expected {
        return Err(MaaError::new(
            MaaCode::VisionError,
            format!(
                "roi mat buffer size mismatch: {} vs {}",
                dst.len(),
                expected
            ),
        ));
    }
    let mut out_idx = 0usize;
    for y in 0..rh {
        let row_start = ((ry + y) * fw + rx) * 4;
        let row_slice = &frame.rgba[row_start..row_start + rw * 4];
        for px in row_slice.as_chunks::<4>().0 {
            dst[out_idx] = px[2];
            dst[out_idx + 1] = px[1];
            dst[out_idx + 2] = px[0];
            out_idx += 3;
        }
    }
    Ok(m)
}

#[cfg(feature = "opencv-oracle")]
fn mat_from_bgr(width: i32, height: i32, bgr: &[u8]) -> Result<Mat, MaaError> {
    let mut m = Mat::new_rows_cols_with_default(height, width, CV_8UC3, Scalar::all(0.0))
        .map_err(vision_err)?;
    let dst = m.data_bytes_mut().map_err(vision_err)?;
    if dst.len() != bgr.len() {
        return Err(MaaError::new(
            MaaCode::VisionError,
            format!(
                "bgr buffer size mismatch: {} vs expected {}",
                bgr.len(),
                dst.len()
            ),
        ));
    }
    dst.copy_from_slice(bgr);
    Ok(m)
}

#[derive(Debug, Clone)]
pub struct TemplateMatch {
    pub template: String,
    pub method: String,
    pub score: f64,
    pub threshold: f64,
    pub matched: bool,
    /// Matched rectangle in frame pixel coordinates.
    pub rect: Option<Rect>,
    pub note: Option<String>,
}

/// Upper bound on cached scaled template variants to keep memory bounded during PC window resizing.
pub const MAX_SCALED_TEMPLATE_CACHE: usize = 512;

/// Template library caching decoded templates by key (relative path or basename).
#[derive(Default)]
pub struct TemplateLibrary {
    templates: RwLock<HashMap<String, Arc<TemplateData>>>,
    scaled: RwLock<HashMap<(String, i32, i32), Arc<TemplateData>>>,
}

impl TemplateLibrary {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get_or_load(&self, key: &str, path: &Path) -> Result<Arc<TemplateData>, MaaError> {
        if let Some(t) = self
            .templates
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
        {
            return Ok(t.clone());
        }
        let loaded = Arc::new(TemplateData::from_png(path)?);
        let mut w = self.templates.write().unwrap_or_else(|e| e.into_inner());
        let entry = w.entry(key.to_string()).or_insert_with(|| loaded.clone());
        Ok(entry.clone())
    }

    /// Loads a 1280x720-baseline template and returns a cached version scaled for `frame_w x frame_h`.
    /// At 1280x720 (identity scale) this delegates directly to `get_or_load` with zero resampling.
    pub fn get_or_load_scaled(
        &self,
        key: &str,
        path: &Path,
        frame_w: u32,
        frame_h: u32,
    ) -> Result<Arc<TemplateData>, MaaError> {
        let base = self.get_or_load(key, path)?;
        let scale = crate::resolution::FrameScale::for_baseline(frame_w, frame_h)?;
        if scale.is_identity() {
            return Ok(base);
        }
        let (tw, th) = scale.scaled_template_size(base.width, base.height);
        if tw == base.width && th == base.height {
            return Ok(base);
        }
        let cache_key = (key.to_string(), tw, th);
        if let Some(t) = self
            .scaled
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&cache_key)
        {
            return Ok(t.clone());
        }
        let resized = Arc::new(crate::resolution::scale_template(&base, tw, th)?);
        let mut w = self.scaled.write().unwrap_or_else(|e| e.into_inner());
        if w.len() >= MAX_SCALED_TEMPLATE_CACHE && !w.contains_key(&cache_key) {
            w.clear();
        }
        let entry = w.entry(cache_key).or_insert_with(|| resized.clone());
        Ok(entry.clone())
    }

    pub fn insert(&self, key: impl Into<String>, data: TemplateData) {
        let key = key.into();
        self.templates
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone(), Arc::new(data));
        self.scaled
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(k, _, _), _| k != &key);
    }

    pub fn len(&self) -> usize {
        self.templates
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn scaled_cache_len(&self) -> usize {
        self.scaled.read().unwrap_or_else(|e| e.into_inner()).len()
    }
}

/// Legacy tight-ROI heuristic bounds retained for unit-test coverage.
#[cfg(test)]
const FAST_MATCH_MAX_SEARCH_POSITIONS: i64 = 256;
#[cfg(test)]
const FAST_MATCH_MAX_TEMPLATE_PIXELS: i64 = 4096;

#[cfg(test)]
#[inline]
fn should_use_fast_zncc_path(region: Rect, templ_w: i32, templ_h: i32) -> bool {
    let search_w = i64::from(region.w - templ_w + 1);
    let search_h = i64::from(region.h - templ_h + 1);
    let tmpl_px = i64::from(templ_w) * i64::from(templ_h);
    search_w > 0
        && search_h > 0
        && search_w.saturating_mul(search_h) <= FAST_MATCH_MAX_SEARCH_POSITIONS
        && tmpl_px > 0
        && tmpl_px <= FAST_MATCH_MAX_TEMPLATE_PIXELS
}

/// Runs `match_template` on `frame` restricted to `roi` (frame pixel coordinates).
pub fn match_template(
    frame: &Frame,
    roi: Option<Rect>,
    templ: &TemplateData,
    threshold: f64,
) -> Result<TemplateMatch, MaaError> {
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
    let full = Rect::full(fw, fh);
    let region = match roi {
        Some(r) => r.clamp_to(fw, fh).ok_or_else(|| {
            MaaError::new(
                MaaCode::InvalidParams,
                format!("roi {:?} does not intersect frame {}x{}", r, fw, fh),
            )
        })?,
        None => full,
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

    if !templ.has_valid_bgr_len() {
        return Err(MaaError::new(
            MaaCode::VisionError,
            format!("invalid template data: {}", templ.name),
        ));
    }
    if region.w < templ.width || region.h < templ.height {
        return Ok(TemplateMatch {
            note: Some(format!(
                "roi {}x{} is smaller than template {}x{}",
                region.w, region.h, templ.width, templ.height
            )),
            ..base
        });
    }

    if let Some(prepared) = templ.prepared_rgb() {
        if prepared.energy() > 1e-12 {
            let fast = crate::fast_match::match_template_zncc_exact(
                frame,
                prepared,
                Some(region),
                threshold,
            );
            if fast.rect.is_some() {
                return Ok(TemplateMatch {
                    template: templ.name.clone(),
                    method: "MatchTemplate".to_string(),
                    score: fast.score,
                    threshold,
                    matched: fast.matched,
                    rect: fast.rect,
                    note: None,
                });
            }
        }
    }

    let score = 0.0;
    Ok(TemplateMatch {
        template: templ.name.clone(),
        method: "MatchTemplate".to_string(),
        score,
        threshold,
        matched: score >= threshold,
        rect: Some(Rect::new(region.x, region.y, templ.width, templ.height)),
        note: None,
    })
}

/// OpenCV oracle implementation of [`match_template`], available under `--features opencv-oracle`.
#[cfg(feature = "opencv-oracle")]
pub fn match_template_opencv(
    frame: &Frame,
    roi: Option<Rect>,
    templ: &TemplateData,
    threshold: f64,
) -> Result<TemplateMatch, MaaError> {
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
    let full = Rect::full(fw, fh);
    let region = match roi {
        Some(r) => r.clamp_to(fw, fh).ok_or_else(|| {
            MaaError::new(
                MaaCode::InvalidParams,
                format!("roi {:?} does not intersect frame {}x{}", r, fw, fh),
            )
        })?,
        None => full,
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

    if !templ.has_valid_bgr_len() {
        return Err(MaaError::new(
            MaaCode::VisionError,
            format!("invalid template data: {}", templ.name),
        ));
    }
    if region.w < templ.width || region.h < templ.height {
        return Ok(TemplateMatch {
            note: Some(format!(
                "roi {}x{} is smaller than template {}x{}",
                region.w, region.h, templ.width, templ.height
            )),
            ..base
        });
    }

    let view_mat = roi_rgba_to_bgr_mat(frame, region)?;
    let tpl_mat = mat_from_bgr(templ.width, templ.height, &templ.bgr)?;
    let view: &Mat = &view_mat;

    let mut result = Mat::default();
    let mask = Mat::default();
    imgproc::match_template(
        view,
        &tpl_mat,
        &mut result,
        imgproc::TM_CCOEFF_NORMED,
        &mask,
    )
    .map_err(vision_err)?;

    let mut min_val = 0f64;
    let mut max_val = 0f64;
    let mut min_loc = core::Point::default();
    let mut max_loc = core::Point::default();
    core::min_max_loc(
        &result,
        Some(&mut min_val),
        Some(&mut max_val),
        Some(&mut min_loc),
        Some(&mut max_loc),
        &mask,
    )
    .map_err(vision_err)?;

    let score = if max_val.is_finite() { max_val } else { 0.0 };
    let matched = score >= threshold;
    let rect = Some(Rect::new(
        region.x + max_loc.x,
        region.y + max_loc.y,
        templ.width,
        templ.height,
    ));
    Ok(TemplateMatch {
        template: templ.name.clone(),
        method: "MatchTemplate".to_string(),
        score,
        threshold,
        matched,
        rect,
        note: None,
    })
}

/// Batch-match multiple `(template, roi, threshold)` queries against a single `frame`,
/// amortizing `RGBA -> RGB` conversion and 2D integral table construction through a shared
/// [`crate::fast_match::FastMatchFrameCache`] for all tight-ROI queries in the batch.
///
/// Queries whose search window or template exceeds the tight-ROI fast-path bounds (or flat
/// zero-energy templates) fall back seamlessly to [`match_template`] (OpenCV SIMD/FFT).
pub fn match_templates_batch(
    frame: &Frame,
    queries: &[(&TemplateData, Option<Rect>, f64)],
) -> Result<Vec<TemplateMatch>, MaaError> {
    if queries.is_empty() {
        return Ok(Vec::new());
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
    let fw = frame.width as i32;
    let fh = frame.height as i32;
    let full = Rect::full(fw, fh);

    // Build the full-frame integral cache at most once when 2+ valid queries can share it.
    let mut cache: Option<crate::fast_match::FastMatchFrameCache> = None;
    if queries.len() >= 2 {
        let valid_candidates = queries
            .iter()
            .filter(|(templ, roi, _)| {
                let region = roi.and_then(|r| r.clamp_to(fw, fh)).unwrap_or(full);
                templ.width > 0
                    && templ.height > 0
                    && region.w >= templ.width
                    && region.h >= templ.height
            })
            .count();
        if valid_candidates >= 2 {
            cache = crate::fast_match::FastMatchFrameCache::from_frame(frame);
        }
    }

    let mut results = Vec::with_capacity(queries.len());
    for &(templ, roi, threshold) in queries {
        if let Some(ref frame_cache) = cache {
            let region = match roi {
                Some(r) => r.clamp_to(fw, fh).ok_or_else(|| {
                    MaaError::new(
                        MaaCode::InvalidParams,
                        format!("roi {:?} does not intersect frame {}x{}", r, fw, fh),
                    )
                })?,
                None => full,
            };
            if templ.has_valid_bgr_len() && region.w >= templ.width && region.h >= templ.height {
                if let Some(prepared) = templ.prepared_rgb() {
                    if prepared.energy() > 1e-12 {
                        let fast = frame_cache.match_exact(prepared, Some(region), threshold);
                        if fast.rect.is_some() {
                            results.push(TemplateMatch {
                                template: templ.name.clone(),
                                method: "MatchTemplate".to_string(),
                                score: fast.score,
                                threshold,
                                matched: fast.matched,
                                rect: fast.rect,
                                note: None,
                            });
                            continue;
                        }
                    }
                }
            }
        }
        results.push(match_template(frame, roi, templ, threshold)?);
    }
    Ok(results)
}

/// Template matching method for one template entry in a task's `method` list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchMethod {
    Ccoeff,
    RgbCount,
    HsvCount,
}

impl MatchMethod {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "Ccoeff" => Some(Self::Ccoeff),
            "RGBCount" => Some(Self::RgbCount),
            "HSVCount" => Some(Self::HsvCount),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ccoeff => "Ccoeff",
            Self::RgbCount => "RGBCount",
            Self::HsvCount => "HSVCount",
        }
    }
}

/// Range used by `colorScales` and `maskRange` (gray ranges are applied to grayscale,
/// color ranges are applied to RGB or HSV pixels depending on the match method).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorRange {
    Gray { lower: i32, upper: i32 },
    Color { lower: [i32; 3], upper: [i32; 3] },
}

#[derive(Debug, Clone)]
pub struct TemplateMatchOptions {
    pub method: MatchMethod,
    pub mask_range: Option<(i32, i32)>,
    pub color_scales: Vec<ColorRange>,
    pub color_with_close: bool,
    pub pure_color: bool,
}

impl Default for TemplateMatchOptions {
    fn default() -> Self {
        Self {
            method: MatchMethod::Ccoeff,
            mask_range: None,
            color_scales: Vec::new(),
            color_with_close: true,
            pure_color: false,
        }
    }
}

#[cfg(feature = "opencv-oracle")]
fn clamp_color_rect(frame: &Frame, roi: Option<Rect>) -> Result<Rect, MaaError> {
    let fw = frame.width as i32;
    let fh = frame.height as i32;
    match roi {
        Some(r) => r.clamp_to(fw, fh).ok_or_else(|| {
            MaaError::new(
                MaaCode::InvalidParams,
                format!("roi {:?} does not intersect frame {}x{}", r, fw, fh),
            )
        }),
        None => Ok(Rect::full(fw, fh)),
    }
}

#[cfg(feature = "opencv-oracle")]
fn validate_template(templ: &TemplateData) -> Result<(), MaaError> {
    if !templ.has_valid_bgr_len() {
        return Err(MaaError::new(
            MaaCode::VisionError,
            format!("invalid template data: {}", templ.name),
        ));
    }
    Ok(())
}

#[cfg(feature = "opencv-oracle")]
fn as_f32_vec(mat: &Mat) -> Result<Vec<f32>, MaaError> {
    let mut conv = Mat::default();
    mat.convert_to(&mut conv, core::CV_32F, 1.0, 0.0)
        .map_err(vision_err)?;
    Ok(conv.data_typed::<f32>().map_err(vision_err)?.to_vec())
}

#[cfg(feature = "opencv-oracle")]
fn calc_mask(
    ranges: &[ColorRange],
    color_src: &Mat,
    gray_src: &Mat,
    with_close: bool,
) -> Result<Mat, MaaError> {
    let mut mask: Option<Mat> = None;
    for range in ranges {
        let mut cur = Mat::default();
        match range {
            ColorRange::Gray { lower, upper } => {
                let lo = Scalar::new(*lower as f64, *lower as f64, *lower as f64, 0.0);
                let hi = Scalar::new(*upper as f64, *upper as f64, *upper as f64, 0.0);
                core::in_range(gray_src, &lo, &hi, &mut cur).map_err(vision_err)?;
            }
            ColorRange::Color { lower, upper } => {
                let lo = Scalar::new(lower[0] as f64, lower[1] as f64, lower[2] as f64, 0.0);
                let hi = Scalar::new(upper[0] as f64, upper[1] as f64, upper[2] as f64, 0.0);
                core::in_range(color_src, &lo, &hi, &mut cur).map_err(vision_err)?;
            }
        }
        mask = match mask {
            None => Some(cur),
            Some(prev) => {
                let mut out = Mat::default();
                let empty = Mat::default();
                core::bitwise_or(&prev, &cur, &mut out, &empty).map_err(vision_err)?;
                Some(out)
            }
        };
    }
    let mut mask = mask.unwrap_or_else(|| {
        Mat::new_rows_cols_with_default(
            gray_src.rows(),
            gray_src.cols(),
            core::CV_8UC1,
            Scalar::all(0.0),
        )
        .unwrap_or_default()
    });
    if with_close {
        let kernel = imgproc::get_structuring_element(
            imgproc::MORPH_RECT,
            core::Size::new(3, 3),
            core::Point::new(-1, -1),
        )
        .map_err(vision_err)?;
        let mut closed = Mat::default();
        imgproc::morphology_ex(
            &mask,
            &mut closed,
            imgproc::MORPH_CLOSE,
            &kernel,
            core::Point::new(-1, -1),
            1,
            // Upstream `cv::morphologyEx` uses its default magic constant border (which
            // preserves binary regions touching the image border). BORDER_REPLICATE is
            // equivalent for the 0/1 masks produced by `in_range` and avoids the border
            // erosion caused by a zero constant border.
            core::BORDER_REPLICATE,
            Scalar::all(0.0),
        )
        .map_err(vision_err)?;
        mask = closed;
    }
    Ok(mask)
}

#[cfg(feature = "opencv-oracle")]
fn valid_max_f32(vals: &[f32], cols: usize) -> (f64, i32, i32) {
    let mut max_val = f64::NEG_INFINITY;
    let mut best_x = 0i32;
    let mut best_y = 0i32;
    if cols == 0 {
        return (0.0, 0, 0);
    }
    for (i, &raw) in vals.iter().enumerate() {
        let v = raw as f64;
        if v.is_finite() && (0.0..=1.0 + 1e-5).contains(&v) && v > max_val {
            max_val = v;
            best_x = (i % cols) as i32;
            best_y = (i / cols) as i32;
        }
    }
    if max_val.is_finite() {
        (max_val, best_x, best_y)
    } else {
        (0.0, 0, 0)
    }
}

/// Template matching with MAA task semantics (`maskRange`, `method=HSVCount/RGBCount`,
/// `colorScales`, `colorWithClose`) using the pure-Rust vision backend.
pub fn match_template_ex(
    frame: &Frame,
    roi: Option<Rect>,
    templ: &TemplateData,
    threshold: f64,
    opts: &TemplateMatchOptions,
) -> Result<TemplateMatch, MaaError> {
    if opts.method == MatchMethod::Ccoeff
        && opts.mask_range.is_none()
        && opts.color_scales.is_empty()
    {
        return match_template(frame, roi, templ, threshold);
    }
    if opts.method != MatchMethod::Ccoeff && opts.pure_color && opts.mask_range.is_none() {
        return crate::color_match::match_pure_color_count(frame, roi, templ, threshold, opts);
    }
    crate::color_match::match_template_ex_pure(frame, roi, templ, threshold, opts)
}

/// OpenCV oracle implementation of [`match_template_ex`], available under `--features opencv-oracle`.
#[cfg(feature = "opencv-oracle")]
pub fn match_template_ex_opencv(
    frame: &Frame,
    roi: Option<Rect>,
    templ: &TemplateData,
    threshold: f64,
    opts: &TemplateMatchOptions,
) -> Result<TemplateMatch, MaaError> {
    if opts.method == MatchMethod::Ccoeff
        && opts.mask_range.is_none()
        && opts.color_scales.is_empty()
    {
        return match_template_opencv(frame, roi, templ, threshold);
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
    validate_template(templ)?;
    let fw = frame.width as i32;
    let fh = frame.height as i32;
    let region = clamp_color_rect(frame, roi)?;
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

    let _ = (fw, fh);
    let view_mat = roi_rgba_to_bgr_mat(frame, region)?;
    let tpl_mat = mat_from_bgr(templ.width, templ.height, &templ.bgr)?;
    let view_bgr: &Mat = &view_mat;

    let mut image_match = Mat::default();
    imgproc::cvt_color_def(view_bgr, &mut image_match, imgproc::COLOR_BGR2RGB)
        .map_err(vision_err)?;
    let mut tpl_match = Mat::default();
    imgproc::cvt_color_def(&tpl_mat, &mut tpl_match, imgproc::COLOR_BGR2RGB).map_err(vision_err)?;

    let need_gray = opts.mask_range.is_some()
        || !opts.color_scales.is_empty()
        || opts.method != MatchMethod::Ccoeff;
    let mut image_gray = Mat::default();
    let mut tpl_gray = Mat::default();
    if need_gray {
        imgproc::cvt_color_def(view_bgr, &mut image_gray, imgproc::COLOR_BGR2GRAY)
            .map_err(vision_err)?;
        imgproc::cvt_color_def(&tpl_mat, &mut tpl_gray, imgproc::COLOR_BGR2GRAY)
            .map_err(vision_err)?;
    }

    let empty = Mat::default();
    let mut matched = Mat::default();

    if let Some((lo, hi)) = opts.mask_range {
        let mask = calc_mask(
            &[ColorRange::Gray {
                lower: lo,
                upper: hi,
            }],
            &tpl_match,
            &tpl_gray,
            false,
        )?;
        let mask_pixels = core::count_non_zero(&mask).map_err(vision_err)?;
        if mask_pixels == 0 {
            return Ok(TemplateMatch {
                score: 0.0,
                matched: false,
                rect: Some(Rect::new(region.x, region.y, templ.width, templ.height)),
                ..base
            });
        }
        if mask_pixels == mask.rows() * mask.cols() {
            imgproc::match_template(
                &image_match,
                &tpl_match,
                &mut matched,
                imgproc::TM_CCOEFF_NORMED,
                &empty,
            )
            .map_err(vision_err)?;
        } else {
            imgproc::match_template(
                &image_match,
                &tpl_match,
                &mut matched,
                imgproc::TM_CCOEFF_NORMED,
                &mask,
            )
            .map_err(vision_err)?;
        }
    } else {
        imgproc::match_template(
            &image_match,
            &tpl_match,
            &mut matched,
            imgproc::TM_CCOEFF_NORMED,
            &empty,
        )
        .map_err(vision_err)?;
    }

    if opts.method == MatchMethod::Ccoeff {
        let cols = matched.cols();
        let vals = as_f32_vec(&matched)?;
        let (score, x, y) = valid_max_f32(&vals, cols.max(0) as usize);
        return Ok(TemplateMatch {
            score,
            matched: score >= threshold,
            rect: Some(Rect::new(
                region.x + x,
                region.y + y,
                templ.width,
                templ.height,
            )),
            ..base
        });
    }

    let mut image_count = Mat::default();
    let mut tpl_count = Mat::default();
    match opts.method {
        MatchMethod::HsvCount => {
            imgproc::cvt_color_def(view_bgr, &mut image_count, imgproc::COLOR_BGR2HSV)
                .map_err(vision_err)?;
            imgproc::cvt_color_def(&tpl_mat, &mut tpl_count, imgproc::COLOR_BGR2HSV)
                .map_err(vision_err)?;
        }
        MatchMethod::RgbCount => {
            image_count = image_match.clone();
            tpl_count = tpl_match.clone();
        }
        MatchMethod::Ccoeff => unreachable!(),
    }

    let templ_active = calc_mask(
        &opts.color_scales,
        &tpl_count,
        &tpl_gray,
        opts.color_with_close,
    )?;
    let image_active = calc_mask(
        &opts.color_scales,
        &image_count,
        &image_gray,
        opts.color_with_close,
    )?;
    let mut templ_active_bin = Mat::default();
    let mut image_active_bin = Mat::default();
    imgproc::threshold(
        &templ_active,
        &mut templ_active_bin,
        1.0,
        1.0,
        imgproc::THRESH_BINARY,
    )
    .map_err(vision_err)?;
    imgproc::threshold(
        &image_active,
        &mut image_active_bin,
        1.0,
        1.0,
        imgproc::THRESH_BINARY,
    )
    .map_err(vision_err)?;

    let tp_fn = core::count_non_zero(&templ_active_bin).map_err(vision_err)? as f32;
    let mut tp = Mat::default();
    imgproc::match_template(
        &image_active_bin,
        &templ_active_bin,
        &mut tp,
        imgproc::TM_CCORR,
        &empty,
    )
    .map_err(vision_err)?;
    let ones =
        Mat::new_rows_cols_with_default(templ.height, templ.width, core::CV_8UC1, Scalar::all(1.0))
            .map_err(vision_err)?;
    let mut sum_active = Mat::default();
    imgproc::match_template(
        &image_active_bin,
        &ones,
        &mut sum_active,
        imgproc::TM_CCORR,
        &empty,
    )
    .map_err(vision_err)?;

    let cols = tp.cols().max(0) as usize;
    let tp_vals = as_f32_vec(&tp)?;
    let sum_vals = as_f32_vec(&sum_active)?;
    let matched_vals = as_f32_vec(&matched)?;
    if tp_vals.len() != sum_vals.len() || tp_vals.len() != matched_vals.len() {
        return Err(MaaError::new(
            MaaCode::VisionError,
            "count method result size mismatch",
        ));
    }
    let mut combined = Vec::with_capacity(tp_vals.len());
    for i in 0..tp_vals.len() {
        let denom = sum_vals[i] + tp_fn;
        let f1 = if denom > 0.0 {
            2.0 * tp_vals[i] / denom
        } else {
            0.0
        };
        let base_val = if opts.pure_color {
            1.0
        } else {
            matched_vals[i]
        };
        combined.push(base_val * f1);
    }
    let (score, x, y) = valid_max_f32(&combined, cols);
    Ok(TemplateMatch {
        score,
        matched: score >= threshold,
        rect: Some(Rect::new(
            region.x + x,
            region.y + y,
            templ.width,
            templ.height,
        )),
        ..base
    })
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    #[test]
    fn scaled_template_cache_stays_bounded_across_repeated_resizes() {
        let lib = TemplateLibrary::new();
        let rgb = vec![120u8; 64 * 32 * 3];
        lib.insert("btn.png", TemplateData::from_rgb("btn.png", 64, 32, &rgb));
        let dummy = Path::new("unused.png");
        for i in 0..(MAX_SCALED_TEMPLATE_CACHE + 40) {
            let fw = 1280 + ((i as u32 + 1) * 4);
            let fh = 720 + ((i as u32 + 1) * 2);
            let _ = lib
                .get_or_load_scaled("btn.png", dummy, fw, fh)
                .expect("scale succeeds");
            assert!(
                lib.scaled_cache_len() <= MAX_SCALED_TEMPLATE_CACHE,
                "scaled cache exceeded cap: {}",
                lib.scaled_cache_len()
            );
        }
        assert!(lib.scaled_cache_len() > 0);
    }

    #[test]
    fn roi_direct_bgr_matches_4k_subregion_accurately() {
        let (fw, fh) = (3840u32, 2160u32);
        let mut rgba = vec![24u8; (fw * fh * 4) as usize];
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        let (tw, th) = (48u32, 32u32);
        let (tx, ty) = (2400u32, 1300u32);
        let mut tpl_bgr = Vec::with_capacity((tw * th * 3) as usize);
        for y in 0..th {
            for x in 0..tw {
                let r = ((x * 5 + y * 3) % 200 + 40) as u8;
                let g = ((x * 2 + y * 7) % 180 + 50) as u8;
                let b = ((x * 7 + y * 2) % 190 + 30) as u8;
                tpl_bgr.push(b);
                tpl_bgr.push(g);
                tpl_bgr.push(r);
                let dst = (((ty + y) * fw + (tx + x)) * 4) as usize;
                rgba[dst] = r;
                rgba[dst + 1] = g;
                rgba[dst + 2] = b;
                rgba[dst + 3] = 255;
            }
        }
        let frame = Frame::new("4k-roi", fw, fh, rgba);
        let tpl = TemplateData {
            name: "patch-4k".to_string(),
            width: tw as i32,
            height: th as i32,
            bgr: tpl_bgr,
            prepared_rgb: OnceLock::new(),
        };
        let roi = Rect::new(2360, 1270, 160, 100);
        let m = match_template(&frame, Some(roi), &tpl, 0.99).unwrap();
        assert!(m.matched, "4K ROI match failed: {m:?}");
        assert_eq!(
            m.rect,
            Some(Rect::new(tx as i32, ty as i32, tw as i32, th as i32))
        );
    }

    #[cfg(feature = "opencv-oracle")]
    #[test]
    fn pure_rust_zncc_matches_opencv_ccoeff_normed_within_tolerance() {
        let (fw, fh) = (320u32, 180u32);
        let mut rgba = vec![18u8; (fw * fh * 4) as usize];
        for y in 0..fh {
            for x in 0..fw {
                let dst = ((y * fw + x) * 4) as usize;
                rgba[dst] = ((x * 3 + y) % 90 + 20) as u8;
                rgba[dst + 1] = ((x + y * 5) % 90 + 20) as u8;
                rgba[dst + 2] = ((x * 2 + y * 3) % 90 + 20) as u8;
                rgba[dst + 3] = 255;
            }
        }
        let (tw, th) = (36u32, 24u32);
        let (tx, ty) = (190u32, 95u32);
        let mut tpl_bgr = Vec::with_capacity((tw * th * 3) as usize);
        for y in 0..th {
            for x in 0..tw {
                let r = ((x * 7 + y * 3) % 180 + 50) as u8;
                let g = ((x * 2 + y * 9) % 170 + 55) as u8;
                let b = ((x * 5 + y * 4) % 160 + 60) as u8;
                tpl_bgr.push(b);
                tpl_bgr.push(g);
                tpl_bgr.push(r);
                let dst = (((ty + y) * fw + (tx + x)) * 4) as usize;
                rgba[dst] = r.saturating_sub(4);
                rgba[dst + 1] = g.saturating_add(3);
                rgba[dst + 2] = b.saturating_sub(2);
                rgba[dst + 3] = 255;
            }
        }
        let frame = Frame::new("parity", fw, fh, rgba);
        let tpl = TemplateData {
            name: "parity-patch".to_string(),
            width: tw as i32,
            height: th as i32,
            bgr: tpl_bgr.clone(),
            prepared_rgb: OnceLock::new(),
        };
        let roi = Rect::new(150, 70, 120, 80);
        let cv_hit = match_template_opencv(&frame, Some(roi), &tpl, 0.90).unwrap();
        let fast_tmpl = crate::fast_match::PreparedRgbTemplate::from_bgr(tw, th, &tpl_bgr).unwrap();
        let fast_hit =
            crate::fast_match::match_template_zncc_exact(&frame, &fast_tmpl, Some(roi), 0.90);

        assert!(cv_hit.matched && fast_hit.matched);
        assert_eq!(cv_hit.rect, fast_hit.rect);
        assert!(
            (cv_hit.score - fast_hit.score).abs() <= 0.01,
            "OpenCV ({}) vs pure-Rust ({}) ZNCC diverged",
            cv_hit.score,
            fast_hit.score
        );
    }

    #[test]
    fn tight_roi_routes_through_fast_zncc_path_while_large_roi_stays_on_opencv() {
        // Tight ROI: (32-24+1) * (28-20+1) = 9 * 9 = 81 <= 256, template 24*20 = 480 <= 4096
        assert!(should_use_fast_zncc_path(Rect::new(10, 10, 32, 28), 24, 20));
        // Large search ROI: (120-36+1) * (80-24+1) = 85 * 57 = 4845 > 256 -> stays on OpenCV
        assert!(!should_use_fast_zncc_path(
            Rect::new(150, 70, 120, 80),
            36,
            24
        ));
        // Large template: 80*80 = 6400 > 4096 -> stays on OpenCV
        assert!(!should_use_fast_zncc_path(Rect::new(0, 0, 84, 84), 80, 80));

        let (fw, fh) = (128u32, 96u32);
        let mut rgba = vec![15u8; (fw * fh * 4) as usize];
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        let (tw, th) = (24u32, 20u32);
        let (tx, ty) = (44u32, 33u32);
        let mut bgr = Vec::with_capacity((tw * th * 3) as usize);
        for y in 0..th {
            for x in 0..tw {
                let r = ((x * 11 + y * 5) % 190 + 35) as u8;
                let g = ((x * 7 + y * 13) % 180 + 40) as u8;
                let b = ((x * 3 + y * 17) % 170 + 45) as u8;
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
        let frame = Frame::new("tight-fast", fw, fh, rgba);
        let tpl = TemplateData {
            name: "tight-btn".to_string(),
            width: tw as i32,
            height: th as i32,
            bgr,
            prepared_rgb: OnceLock::new(),
        };
        let tight_roi = Rect::new(40, 30, 32, 28);
        let hit = match_template(&frame, Some(tight_roi), &tpl, 0.99).unwrap();
        assert!(hit.matched, "tight-ROI fast path missed: {hit:?}");
        assert!(hit.score > 0.9999);
        assert_eq!(
            hit.rect,
            Some(Rect::new(tx as i32, ty as i32, tw as i32, th as i32))
        );
    }

    #[test]
    fn match_templates_batch_shares_frame_cache_and_matches_standalone_results() {
        let (fw, fh) = (160u32, 120u32);
        let mut rgba = vec![20u8; (fw * fh * 4) as usize];
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        let mut make_tpl =
            |name: &str, tw: u32, th: u32, tx: u32, ty: u32, seed: u32| -> TemplateData {
                let mut bgr = Vec::with_capacity((tw * th * 3) as usize);
                for y in 0..th {
                    for x in 0..tw {
                        let r = ((x * 7 + y * 5 + seed * 13) % 190 + 35) as u8;
                        let g = ((x * 3 + y * 11 + seed * 7) % 180 + 40) as u8;
                        let b = ((x * 9 + y * 2 + seed * 17) % 170 + 45) as u8;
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
                TemplateData {
                    name: name.to_string(),
                    width: tw as i32,
                    height: th as i32,
                    bgr,
                    prepared_rgb: OnceLock::new(),
                }
            };
        let tpl_a = make_tpl("btn-a", 20, 16, 25, 18, 1);
        let tpl_b = make_tpl("btn-b", 18, 20, 108, 72, 2);
        let frame = Frame::new("batch", fw, fh, rgba);

        let roi_a = Some(Rect::new(20, 14, 30, 24));
        let roi_b = Some(Rect::new(102, 68, 28, 28));
        let batch =
            match_templates_batch(&frame, &[(&tpl_a, roi_a, 0.99), (&tpl_b, roi_b, 0.99)]).unwrap();
        assert_eq!(batch.len(), 2);
        assert!(batch[0].matched);
        assert_eq!(batch[0].rect, Some(Rect::new(25, 18, 20, 16)));
        assert!(batch[1].matched);
        assert_eq!(batch[1].rect, Some(Rect::new(108, 72, 18, 20)));
    }

    #[test]
    fn prepared_rgb_is_lazily_cached_and_reused_by_pointer() {
        let mut rgb = Vec::with_capacity(16 * 16 * 3);
        for i in 0..(16 * 16) {
            rgb.push((i % 251) as u8);
            rgb.push(((i * 3) % 251) as u8);
            rgb.push(((i * 7) % 251) as u8);
        }
        let tpl = TemplateData::from_rgb("cached.png", 16, 16, &rgb);
        let p1 = tpl.prepared_rgb().expect("valid prepared rgb");
        let p2 = tpl.prepared_rgb().expect("cached prepared rgb");
        assert!(std::ptr::eq(p1, p2));
        let cloned = tpl.clone();
        assert_eq!(cloned.prepared_rgb().unwrap().energy(), p1.energy());
    }

    #[test]
    fn template_library_insert_invalidates_scaled_cache_for_overwritten_key() {
        let lib = TemplateLibrary::new();
        let dummy = Path::new("unused.png");
        let v1 = vec![10u8; 32 * 32 * 3];
        let v2 = vec![220u8; 32 * 32 * 3];

        lib.insert("btn.png", TemplateData::from_rgb("btn.png", 32, 32, &v1));
        let scaled_v1 = lib
            .get_or_load_scaled("btn.png", dummy, 1920, 1080)
            .unwrap();
        assert_eq!(lib.scaled_cache_len(), 1);
        assert_eq!(scaled_v1.bgr[0], 10);

        lib.insert("btn.png", TemplateData::from_rgb("btn.png", 32, 32, &v2));
        assert_eq!(lib.scaled_cache_len(), 0);
        let scaled_v2 = lib
            .get_or_load_scaled("btn.png", dummy, 1920, 1080)
            .unwrap();
        assert_eq!(scaled_v2.bgr[0], 220);
    }

    #[test]
    fn match_template_rejects_overflowing_template_dimensions() {
        let frame = Frame::new("f", 32, 32, vec![0u8; 32 * 32 * 4]);
        let bad = TemplateData::from_bgr("overflow", 50_000, 50_000, Vec::new());
        assert!(!bad.has_valid_bgr_len());
        assert!(match_template(&frame, None, &bad, 0.8).is_err());
        assert!(match_templates_batch(&frame, &[(&bad, None, 0.8)]).is_err());
    }
}
