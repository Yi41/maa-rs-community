//! M1-A3 vision tests for `match_template_ex`: Ccoeff default, maskRange, HSVCount/RGBCount,
//! colorScales/colorWithClose/pureColor.

use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_vision::{
    match_template, match_template_ex, ColorRange, MatchMethod, TemplateData, TemplateMatchOptions,
};

fn frame_rgba(w: u32, h: u32, bg: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h) as usize * 4);
    for _ in 0..(w * h) {
        out.extend_from_slice(&bg);
    }
    out
}

fn paint_rgb(buf: &mut [u8], fw: u32, rect: Rect, rgb: &[u8]) {
    for y in 0..rect.h {
        for x in 0..rect.w {
            let src = ((y * rect.w + x) * 3) as usize;
            let dst = (((rect.y + y) as u32 * fw + (rect.x + x) as u32) * 4) as usize;
            buf[dst] = rgb[src];
            buf[dst + 1] = rgb[src + 1];
            buf[dst + 2] = rgb[src + 2];
            buf[dst + 3] = 255;
        }
    }
}

fn bright_pattern(w: u32, h: u32, seed: u32) -> Vec<u8> {
    let mut s = seed.wrapping_mul(2654435761).wrapping_add(99);
    let mut out = Vec::with_capacity((w * h * 3) as usize);
    for _ in 0..(w * h) {
        s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        out.push(120 + ((s >> 24) as u8 % 100));
        out.push(120 + ((s >> 16) as u8 % 100));
        out.push(120 + ((s >> 8) as u8 % 100));
    }
    out
}

fn grayscale_estimate(rgb: &[u8]) -> u8 {
    let r = rgb[0] as u32;
    let g = rgb[1] as u32;
    let b = rgb[2] as u32;
    ((29 * b + 150 * g + 77 * r + 128) >> 8) as u8
}

#[test]
fn default_ex_options_delegate_to_legacy_ccoeff_exactly() {
    let pat = bright_pattern(24, 16, 7);
    let mut buf = frame_rgba(160, 120, [20, 30, 40, 255]);
    let rect = Rect::new(50, 40, 24, 16);
    paint_rgb(&mut buf, 160, rect, &pat);
    let frame = Frame::new("f", 160, 120, buf);
    let tpl = TemplateData::from_rgb("t.png", 24, 16, &pat);
    let legacy = match_template(&frame, None, &tpl, 0.9).unwrap();
    let ex = match_template_ex(&frame, None, &tpl, 0.9, &TemplateMatchOptions::default()).unwrap();
    assert!(
        (legacy.score - ex.score).abs() < 1e-6,
        "{} vs {}",
        legacy.score,
        ex.score
    );
    assert_eq!(legacy.rect, ex.rect);
    assert_eq!(legacy.matched, ex.matched);
    assert_eq!(ex.method, "MatchTemplate");
    assert!(ex.matched);
    assert_eq!(ex.rect, Some(rect));
}

#[test]
fn mask_range_matches_only_bright_template_region() {
    let (w, h) = (16u32, 16u32);
    let pat = bright_pattern(8, 16, 3);
    // Template: left 8 columns bright pattern, right 8 columns black.
    let mut tpl_rgb = vec![0u8; (w * h * 3) as usize];
    for y in 0..16 {
        for x in 0..8 {
            let src = ((y * 8 + x) * 3) as usize;
            let dst = ((y * 16 + x) * 3) as usize;
            tpl_rgb[dst..dst + 3].copy_from_slice(&pat[src..src + 3]);
        }
    }
    assert!(grayscale_estimate(&pat[0..3]) > 100);
    let tpl = TemplateData::from_rgb("masked.png", w, h, &tpl_rgb);

    // Frame: left half exact pattern, right half high-contrast checkerboard (uncorrelated
    // with the template's black half, so unmasked Ccoeff is clearly lower).
    let mut frame_patch = vec![0u8; (w * h * 3) as usize];
    for y in 0..16 {
        for x in 0..16 {
            let dst = ((y * 16 + x) * 3) as usize;
            if x < 8 {
                let src = ((y * 8 + x) * 3) as usize;
                frame_patch[dst..dst + 3].copy_from_slice(&pat[src..src + 3]);
            } else {
                let v = if (x + y) % 2 == 0 { 255 } else { 0 };
                frame_patch[dst..dst + 3].copy_from_slice(&[v, v, v]);
            }
        }
    }
    let mut buf = frame_rgba(200, 160, [30, 30, 30, 255]);
    let loc = Rect::new(60, 40, 16, 16);
    paint_rgb(&mut buf, 200, loc, &frame_patch);
    let frame = Frame::new("f", 200, 160, buf);

    let unmasked =
        match_template_ex(&frame, None, &tpl, 0.9, &TemplateMatchOptions::default()).unwrap();
    let masked = match_template_ex(
        &frame,
        None,
        &tpl,
        0.9,
        &TemplateMatchOptions {
            mask_range: Some((100, 255)),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(masked.matched, "masked score={}", masked.score);
    assert!(masked.score > 0.95, "masked score={}", masked.score);
    assert_eq!(masked.rect, Some(loc));
    assert!(
        unmasked.score < masked.score - 0.2,
        "unmasked={} masked={}",
        unmasked.score,
        masked.score
    );

    // All-zero mask (black template with [100,255]) -> score 0, not matched.
    let black = TemplateData::from_rgb("black.png", 8, 8, &[0u8; 8 * 8 * 3]);
    let zero_mask = match_template_ex(
        &frame,
        None,
        &black,
        0.1,
        &TemplateMatchOptions {
            mask_range: Some((100, 255)),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(zero_mask.score, 0.0);
    assert!(!zero_mask.matched);
}

#[test]
fn hsv_count_uses_color_scales_and_pure_color() {
    // 12x12 template: left 6 cols blue (HSV hue 120), right 6 cols green (hue 60).
    let mut tpl_rgb = Vec::with_capacity(12 * 12 * 3);
    for _y in 0..12 {
        for x in 0..12 {
            if x < 6 {
                tpl_rgb.extend_from_slice(&[0, 0, 255]);
            } else {
                tpl_rgb.extend_from_slice(&[0, 255, 0]);
            }
        }
    }
    let tpl = TemplateData::from_rgb("bluegreen.png", 12, 12, &tpl_rgb);
    let blue_range = ColorRange::Color {
        lower: [100, 200, 200],
        upper: [140, 255, 255],
    };

    let mut buf = frame_rgba(160, 120, [20, 20, 20, 255]);
    let loc = Rect::new(40, 30, 12, 12);
    paint_rgb(&mut buf, 160, loc, &tpl_rgb);
    let frame_exact = Frame::new("exact", 160, 120, buf);

    let count = match_template_ex(
        &frame_exact,
        None,
        &tpl,
        0.95,
        &TemplateMatchOptions {
            method: MatchMethod::HsvCount,
            color_scales: vec![blue_range],
            color_with_close: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(count.matched, "exact HSVCount score={}", count.score);
    assert!(count.score > 0.97, "score={}", count.score);
    assert_eq!(count.rect, Some(loc));

    let count_no_close = match_template_ex(
        &frame_exact,
        None,
        &tpl,
        0.95,
        &TemplateMatchOptions {
            method: MatchMethod::HsvCount,
            color_scales: vec![blue_range],
            color_with_close: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        count_no_close.matched,
        "no-close score={}",
        count_no_close.score
    );
    assert!(count_no_close.score > 0.97);

    // Frame patch: blue left half, red right half. With pureColor, count F1 is 1.0
    // because all template active (blue) pixels are present.
    let mut alt_patch = Vec::with_capacity(12 * 12 * 3);
    for _y in 0..12 {
        for x in 0..12 {
            if x < 6 {
                alt_patch.extend_from_slice(&[0, 0, 255]);
            } else {
                alt_patch.extend_from_slice(&[255, 0, 0]);
            }
        }
    }
    let mut buf = frame_rgba(160, 120, [20, 20, 20, 255]);
    paint_rgb(&mut buf, 160, loc, &alt_patch);
    let frame_alt = Frame::new("alt", 160, 120, buf);
    let pure = match_template_ex(
        &frame_alt,
        None,
        &tpl,
        0.9,
        &TemplateMatchOptions {
            method: MatchMethod::HsvCount,
            color_scales: vec![blue_range],
            pure_color: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(pure.matched, "pureColor score={}", pure.score);
    assert!(pure.score > 0.97, "pureColor score={}", pure.score);
    assert_eq!(pure.rect, Some(loc));

    // No blue anywhere -> F1 0 -> not matched.
    let buf = frame_rgba(160, 120, [255, 0, 0, 255]);
    let frame_red = Frame::new("red", 160, 120, buf);
    let none = match_template_ex(
        &frame_red,
        None,
        &tpl,
        0.1,
        &TemplateMatchOptions {
            method: MatchMethod::HsvCount,
            color_scales: vec![blue_range],
            pure_color: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        !none.matched,
        "red frame must not match blue scale, score={}",
        none.score
    );
    assert!(none.score < 0.05, "score={}", none.score);
}

#[test]
fn rgb_count_f1_drops_when_image_active_area_exceeds_template() {
    // 8x8 pure blue template, pureColor bypasses Ccoeff base.
    let blue = vec![0u8, 0, 255];
    let mut tpl_rgb = Vec::new();
    for _ in 0..64 {
        tpl_rgb.extend_from_slice(&blue);
    }
    let tpl = TemplateData::from_rgb("blue.png", 8, 8, &tpl_rgb);
    let opts = TemplateMatchOptions {
        method: MatchMethod::RgbCount,
        color_scales: vec![ColorRange::Color {
            lower: [0, 0, 230],
            upper: [10, 10, 255],
        }],
        color_with_close: false,
        pure_color: true,
        ..Default::default()
    };

    let mut buf = frame_rgba(80, 60, [20, 20, 20, 255]);
    let loc = Rect::new(20, 10, 8, 8);
    // Only left 4 columns blue; right 4 columns white.
    let mut half = vec![0u8; 8 * 8 * 3];
    for y in 0..8 {
        for x in 0..8 {
            let px: [u8; 3] = if x < 4 { [0, 0, 255] } else { [255, 255, 255] };
            let dst = ((y * 8 + x) * 3) as usize;
            half[dst..dst + 3].copy_from_slice(&px);
        }
    }
    paint_rgb(&mut buf, 80, loc, &half);
    let frame = Frame::new("f", 80, 60, buf);
    let res = match_template_ex(&frame, None, &tpl, 0.5, &opts).unwrap();
    // tp=32, sum_active=32, tp_fn=64 -> f1 = 2*32/(32+64) = 0.6667.
    assert!((res.score - 2.0 / 3.0).abs() < 0.02, "score={}", res.score);
    assert!(res.matched);
    // All-ones template means several x offsets tie with the same total active count;
    // the located window must still be 8x8 at the patch's y.
    let rr = res.rect.unwrap();
    assert_eq!((rr.w, rr.h, rr.y), (8, 8, 10));

    // Full blue patch -> f1 1.0.
    let mut buf = frame_rgba(80, 60, [20, 20, 20, 255]);
    paint_rgb(&mut buf, 80, loc, &tpl_rgb);
    let frame_full = Frame::new("full", 80, 60, buf);
    let full = match_template_ex(&frame_full, None, &tpl, 0.9, &opts).unwrap();
    assert!(full.score > 0.98, "full score={}", full.score);
    assert!(full.matched);
}

#[test]
fn pure_rust_match_template_ex_parity_across_all_modes() {
    let (w, h) = (16u32, 16u32);
    let pat = bright_pattern(8, 16, 17);
    let mut tpl_rgb = vec![0u8; (w * h * 3) as usize];
    for y in 0..16 {
        for x in 0..16 {
            let dst = ((y * 16 + x) * 3) as usize;
            if x < 8 {
                let src = ((y * 8 + x) * 3) as usize;
                tpl_rgb[dst..dst + 3].copy_from_slice(&pat[src..src + 3]);
            } else {
                tpl_rgb[dst..dst + 3].copy_from_slice(&[0, 0, 255]);
            }
        }
    }
    let tpl = TemplateData::from_rgb("parity.png", w, h, &tpl_rgb);

    let mut buf = frame_rgba(120, 90, [25, 25, 25, 255]);
    let loc = Rect::new(42, 31, 16, 16);
    paint_rgb(&mut buf, 120, loc, &tpl_rgb);
    let frame = Frame::new("parity-frame", 120, 90, buf);
    let roi = Some(Rect::new(28, 20, 48, 40));

    let blue_hsv = ColorRange::Color {
        lower: [100, 200, 200],
        upper: [140, 255, 255],
    };
    let blue_rgb = ColorRange::Color {
        lower: [0, 0, 220],
        upper: [20, 20, 255],
    };

    let cases = [
        ("ccoeff_default", TemplateMatchOptions::default()),
        (
            "ccoeff_masked",
            TemplateMatchOptions {
                mask_range: Some((90, 255)),
                ..Default::default()
            },
        ),
        (
            "hsv_combined_close",
            TemplateMatchOptions {
                method: MatchMethod::HsvCount,
                color_scales: vec![blue_hsv],
                color_with_close: true,
                pure_color: false,
                ..Default::default()
            },
        ),
        (
            "hsv_combined_no_close",
            TemplateMatchOptions {
                method: MatchMethod::HsvCount,
                color_scales: vec![blue_hsv],
                color_with_close: false,
                pure_color: false,
                ..Default::default()
            },
        ),
        (
            "hsv_pure_color",
            TemplateMatchOptions {
                method: MatchMethod::HsvCount,
                color_scales: vec![blue_hsv],
                color_with_close: true,
                pure_color: true,
                ..Default::default()
            },
        ),
        (
            "rgb_combined",
            TemplateMatchOptions {
                method: MatchMethod::RgbCount,
                color_scales: vec![blue_rgb],
                color_with_close: false,
                pure_color: false,
                ..Default::default()
            },
        ),
        (
            "rgb_pure_color",
            TemplateMatchOptions {
                method: MatchMethod::RgbCount,
                color_scales: vec![blue_rgb],
                color_with_close: false,
                pure_color: true,
                ..Default::default()
            },
        ),
    ];

    for (label, opts) in cases {
        let cv = match_template_ex(&frame, roi, &tpl, 0.85, &opts).unwrap();
        let pure = maa_vision::match_template_ex_pure(&frame, roi, &tpl, 0.85, &opts).unwrap();
        assert_eq!(cv.matched, pure.matched, "{label}: matched mismatch");
        assert!(
            (cv.score - pure.score).abs() < 1e-4,
            "{label}: cv={} pure={}",
            cv.score,
            pure.score
        );
        assert_eq!(cv.rect, pure.rect, "{label}: rect mismatch");
    }
}
