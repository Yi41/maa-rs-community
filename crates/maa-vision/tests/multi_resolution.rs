use std::path::Path;
use std::sync::Arc;

use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_vision::{
    match_template, normalize_frame_to_baseline, resize_frame, scale_template_for_frame,
    FrameScale, TemplateData, TemplateLibrary, BASELINE_HEIGHT, BASELINE_WIDTH,
};

/// Smooth-featured synthetic button (large geometric shapes survive OpenCV resampling cleanly).
fn synthetic_button_rgb(w: u32, h: u32) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            let border = x < 4 || y < 4 || x + 4 >= w || y + 4 >= h;
            let diag = (x as i32 - y as i32).abs() < 6;
            let inner_box = x >= w / 4 && x < (w * 3) / 4 && y >= h / 4 && y < (h * 3) / 4;
            let (r, g, b) = if border {
                (235, 195, 45)
            } else if diag {
                (30, 160, 240)
            } else if inner_box {
                (220, 65, 90)
            } else {
                (45, 55, 70)
            };
            rgb.push(r);
            rgb.push(g);
            rgb.push(b);
        }
    }
    rgb
}

fn make_1280x720_scene(rect: Rect, patch_rgb: &[u8]) -> Frame {
    let fw = BASELINE_WIDTH;
    let fh = BASELINE_HEIGHT;
    let mut rgba = Vec::with_capacity((fw * fh * 4) as usize);
    for y in 0..fh {
        for x in 0..fw {
            rgba.push(((x * 2 + y) % 90 + 15) as u8);
            rgba.push(((x + y * 3) % 80 + 20) as u8);
            rgba.push(((x * 3 + y * 2) % 85 + 25) as u8);
            rgba.push(255);
        }
    }
    for y in 0..rect.h {
        for x in 0..rect.w {
            let src = ((y * rect.w + x) * 3) as usize;
            let dst = (((rect.y + y) as u32 * fw + (rect.x + x) as u32) * 4) as usize;
            rgba[dst] = patch_rgb[src];
            rgba[dst + 1] = patch_rgb[src + 1];
            rgba[dst + 2] = patch_rgb[src + 2];
            rgba[dst + 3] = 255;
        }
    }
    Frame::new("scene-1280x720", fw, fh, rgba)
}

#[test]
fn frame_scale_handles_16_9_ultrawide_tablet_and_rejects_zero() {
    let id = FrameScale::for_baseline(1280, 720).unwrap();
    assert!(id.is_identity());
    assert_eq!((id.norm_w, id.norm_h), (1280, 720));

    for (w, h, sx, sy) in [
        (1600, 900, 1.25, 1.25),
        (1920, 1080, 1.5, 1.5),
        (2560, 1440, 2.0, 2.0),
        (3840, 2160, 3.0, 3.0),
        (640, 360, 0.5, 0.5),
    ] {
        let s = FrameScale::for_baseline(w, h).unwrap();
        assert_eq!((s.norm_w, s.norm_h), (1280, 720));
        assert!((s.scale_x - sx).abs() < 1e-9, "{w}x{h}");
        assert!((s.scale_y - sy).abs() < 1e-9, "{w}x{h}");
    }

    // 21:9 ultrawide: height fixed to 720, width scaled proportionally
    let uw = FrameScale::for_baseline(2560, 1080).unwrap();
    assert_eq!(uw.norm_h, 720);
    assert_eq!(uw.norm_w, 1707);
    assert!((uw.scale_y - 1.5).abs() < 1e-9);

    // 4:3 tablet: width fixed to 1280, height scaled proportionally
    let tab = FrameScale::for_baseline(1440, 1080).unwrap();
    assert_eq!(tab.norm_w, 1280);
    assert_eq!(tab.norm_h, 960);
    assert!((tab.scale_x - 1.125).abs() < 1e-9);

    assert!(FrameScale::for_baseline(0, 720).is_err());
    assert!(FrameScale::for_baseline(1280, 0).is_err());
}

#[test]
fn template_matching_succeeds_across_1600x900_1920x1080_and_2560x1440() {
    let base_rect = Rect::new(560, 280, 96, 48);
    let base_roi = Rect::new(500, 240, 240, 140);
    let btn_rgb = synthetic_button_rgb(96, 48);
    let base_tpl = TemplateData::from_rgb("btn.png", 96, 48, &btn_rgb);
    let base_scene = make_1280x720_scene(base_rect, &btn_rgb);

    for (w, h) in [(1280, 720), (1600, 900), (1920, 1080), (2560, 1440)] {
        let frame = resize_frame(&base_scene, w, h).unwrap();
        let expected_rect = base_rect.scale_from_baseline(w as i32, h as i32);
        let scaled_roi = base_roi
            .scale_from_baseline_clamped(w as i32, h as i32)
            .unwrap();

        // Path A: scale 1280x720 template to native frame size and match directly
        let scaled_tpl = scale_template_for_frame(&base_tpl, w, h).unwrap();
        let m_native = match_template(&frame, Some(scaled_roi), &scaled_tpl, 0.90).unwrap();
        assert!(
            m_native.matched,
            "native match failed at {w}x{h}: score={}",
            m_native.score
        );
        let got_native = m_native.rect.unwrap();
        assert!(
            (got_native.x - expected_rect.x).abs() <= 2
                && (got_native.y - expected_rect.y).abs() <= 2
                && (got_native.w - expected_rect.w).abs() <= 2
                && (got_native.h - expected_rect.h).abs() <= 2,
            "native rect mismatch at {w}x{h}: got {:?} expected {:?}",
            got_native,
            expected_rect
        );

        // Path B: normalize frame back to 1280x720 baseline, match unscaled template, map back
        let (norm_frame, scale) = normalize_frame_to_baseline(&frame).unwrap();
        assert_eq!((norm_frame.width, norm_frame.height), (1280, 720));
        let m_norm = match_template(&norm_frame, Some(base_roi), &base_tpl, 0.90).unwrap();
        assert!(
            m_norm.matched,
            "normalized match failed at {w}x{h}: score={}",
            m_norm.score
        );
        let mapped = scale.rect_to_source(m_norm.rect.unwrap());
        assert!(
            (mapped.x - expected_rect.x).abs() <= 2 && (mapped.y - expected_rect.y).abs() <= 2,
            "mapped rect mismatch at {w}x{h}: got {:?} expected {:?}",
            mapped,
            expected_rect
        );
    }
}

#[test]
fn template_library_caches_scaled_variants_without_resampling_1280x720() {
    let path = std::env::temp_dir().join(format!("maa-vision-multires-{}.png", std::process::id()));
    let btn_rgb = synthetic_button_rgb(80, 40);
    image::RgbImage::from_raw(80, 40, btn_rgb)
        .unwrap()
        .save(&path)
        .unwrap();

    let lib = TemplateLibrary::new();
    let base = lib.get_or_load("btn", &path).unwrap();
    let id = lib.get_or_load_scaled("btn", &path, 1280, 720).unwrap();
    assert!(Arc::ptr_eq(&base, &id), "1280x720 must return identity Arc");

    let s1 = lib.get_or_load_scaled("btn", &path, 1920, 1080).unwrap();
    assert_eq!((s1.width, s1.height), (120, 60));
    let s2 = lib.get_or_load_scaled("btn", &path, 1920, 1080).unwrap();
    assert!(
        Arc::ptr_eq(&s1, &s2),
        "second 1920x1080 lookup must hit scaled cache"
    );

    let s2k = lib.get_or_load_scaled("btn", &path, 2560, 1440).unwrap();
    assert_eq!((s2k.width, s2k.height), (160, 80));
    assert_eq!(lib.len(), 1, "base template count must remain 1");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn real_cn_template_matches_when_vendor_resource_is_present() {
    let tpl_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../vendor/MaaAssistantArknights/resource/template/StartUp/Start.png");
    if !tpl_path.exists() {
        return;
    }
    let img = image::open(&tpl_path).unwrap().to_rgb8();
    let (tw, th) = img.dimensions();
    let base_rect = Rect::new(540, 480, tw as i32, th as i32);
    let base_roi = Rect::new(480, 440, tw as i32 + 120, th as i32 + 100);
    let base_scene = make_1280x720_scene(base_rect, img.as_raw());
    let base_tpl = TemplateData::from_png(&tpl_path).unwrap();

    for (w, h) in [(1600, 900), (1920, 1080), (2560, 1440)] {
        let frame = resize_frame(&base_scene, w, h).unwrap();
        let scaled_tpl = scale_template_for_frame(&base_tpl, w, h).unwrap();
        let scaled_roi = base_roi
            .scale_from_baseline_clamped(w as i32, h as i32)
            .unwrap();
        let m = match_template(&frame, Some(scaled_roi), &scaled_tpl, 0.85).unwrap();
        assert!(
            m.matched,
            "real CN template failed at {w}x{h}: score={}",
            m.score
        );
    }
}

fn embed_in_black_frame(
    outer_w: u32,
    outer_h: u32,
    offset_x: u32,
    offset_y: u32,
    inner: &Frame,
) -> Frame {
    let mut rgba = vec![0u8; (outer_w * outer_h * 4) as usize];
    for px in rgba.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    let inner_stride = inner.width as usize * 4;
    let outer_stride = outer_w as usize * 4;
    for y in 0..inner.height as usize {
        let dst = (offset_y as usize + y) * outer_stride + offset_x as usize * 4;
        let src = y * inner_stride;
        rgba[dst..dst + inner_stride].copy_from_slice(&inner.rgba[src..src + inner_stride]);
    }
    Frame::new(format!("boxed-{outer_w}x{outer_h}"), outer_w, outer_h, rgba)
}

#[test]
fn pc_letterbox_16_10_and_pillarbox_21_9_viewport_detection_and_matching() {
    let base_rect = Rect::new(560, 280, 96, 48);
    let base_roi = Rect::new(500, 240, 240, 140);
    let btn_rgb = synthetic_button_rgb(96, 48);
    let base_tpl = TemplateData::from_rgb("btn.png", 96, 48, &btn_rgb);
    let base_scene = make_1280x720_scene(base_rect, &btn_rgb);
    let scene_1080 = resize_frame(&base_scene, 1920, 1080).unwrap();

    // 1. 16:10 laptop (1920x1200) with 60px top/bottom black bars
    let laptop = embed_in_black_frame(1920, 1200, 0, 60, &scene_1080);
    let vp_laptop = maa_vision::detect_letterbox_viewport(&laptop);
    assert_eq!(vp_laptop, Rect::new(0, 60, 1920, 1080));
    let prep_laptop = maa_vision::prepare_template_frame(&laptop).unwrap();
    assert_eq!(
        (prep_laptop.frame().width, prep_laptop.frame().height),
        (1280, 720)
    );
    let m1 = match_template(prep_laptop.frame(), Some(base_roi), &base_tpl, 0.90).unwrap();
    assert!(m1.matched, "16:10 letterbox match failed: {}", m1.score);
    let native_r1 = prep_laptop.transform().rect_to_source(m1.rect.unwrap());
    let exp_1080 = base_rect.scale_from_baseline(1920, 1080);
    assert!(
        (native_r1.x - exp_1080.x).abs() <= 2 && (native_r1.y - (exp_1080.y + 60)).abs() <= 2,
        "16:10 native rect mismatch: got {:?}, expected x={} y={}",
        native_r1,
        exp_1080.x,
        exp_1080.y + 60
    );

    // 2. 21:9 ultrawide (2560x1080) with 320px left/right black bars
    let ultrawide = embed_in_black_frame(2560, 1080, 320, 0, &scene_1080);
    let vp_uw = maa_vision::detect_letterbox_viewport(&ultrawide);
    assert_eq!(vp_uw, Rect::new(320, 0, 1920, 1080));
    let prep_uw = maa_vision::prepare_template_frame(&ultrawide).unwrap();
    assert_eq!((prep_uw.frame().width, prep_uw.frame().height), (1280, 720));
    let m2 = match_template(prep_uw.frame(), Some(base_roi), &base_tpl, 0.90).unwrap();
    assert!(m2.matched, "21:9 pillarbox match failed: {}", m2.score);
    let native_r2 = prep_uw.transform().rect_to_source(m2.rect.unwrap());
    assert!(
        (native_r2.x - (exp_1080.x + 320)).abs() <= 2 && (native_r2.y - exp_1080.y).abs() <= 2,
        "21:9 native rect mismatch: got {:?}, expected x={} y={}",
        native_r2,
        exp_1080.x + 320,
        exp_1080.y
    );

    // 3. All-black loading screen on 21:9 must NEVER be cropped
    let black_uw = Frame::new("black-uw", 2560, 1080, vec![0u8; 2560 * 1080 * 4]);
    assert_eq!(
        maa_vision::detect_letterbox_viewport(&black_uw),
        Rect::full(2560, 1080)
    );

    // 4. 4K (3840x2160) downscales cleanly to 1280x720 via INTER_AREA and matches
    let scene_4k = resize_frame(&base_scene, 3840, 2160).unwrap();
    let prep_4k = maa_vision::prepare_template_frame(&scene_4k).unwrap();
    assert_eq!((prep_4k.frame().width, prep_4k.frame().height), (1280, 720));
    let m4k = match_template(prep_4k.frame(), Some(base_roi), &base_tpl, 0.90).unwrap();
    assert!(m4k.matched, "4K match failed: {}", m4k.score);
}

#[test]
fn pure_rust_resizer_matches_opencv_across_pc_resolutions() {
    let base_rect = Rect::new(560, 280, 96, 48);
    let base_roi = Rect::new(500, 240, 240, 140);
    let btn_rgb = synthetic_button_rgb(96, 48);
    let base_tpl = TemplateData::from_rgb("btn.png", 96, 48, &btn_rgb);
    let base_scene = make_1280x720_scene(base_rect, &btn_rgb);

    for (w, h) in [(1600, 900), (1920, 1080), (2560, 1440)] {
        #[cfg(feature = "opencv-oracle")]
        let frame_cv = maa_vision::resize_frame_opencv(&base_scene, w, h).unwrap();
        #[cfg(not(feature = "opencv-oracle"))]
        let frame_cv = resize_frame(&base_scene, w, h).unwrap();
        let frame_pure = maa_vision::resize_frame_pure(&base_scene, w, h).unwrap();
        assert_eq!((frame_pure.width, frame_pure.height), (w, h));

        let scaled_tpl_base = scale_template_for_frame(&base_tpl, w, h).unwrap();
        #[cfg(feature = "opencv-oracle")]
        let scaled_tpl_cv = maa_vision::scale_template_opencv(
            &base_tpl,
            scaled_tpl_base.width,
            scaled_tpl_base.height,
        )
        .unwrap();
        #[cfg(not(feature = "opencv-oracle"))]
        let scaled_tpl_cv = scaled_tpl_base;
        let scaled_tpl_pure =
            maa_vision::resize_template_pure(&base_tpl, scaled_tpl_cv.width, scaled_tpl_cv.height)
                .unwrap();
        assert_eq!(
            (scaled_tpl_pure.width, scaled_tpl_pure.height),
            (scaled_tpl_cv.width, scaled_tpl_cv.height)
        );

        let scaled_roi = base_roi
            .scale_from_baseline_clamped(w as i32, h as i32)
            .unwrap();
        let expected_rect = base_rect.scale_from_baseline(w as i32, h as i32);

        let m_cv = match_template(&frame_cv, Some(scaled_roi), &scaled_tpl_cv, 0.90).unwrap();
        let m_pure = match_template(&frame_pure, Some(scaled_roi), &scaled_tpl_pure, 0.90).unwrap();
        assert!(
            m_pure.matched,
            "pure resize match failed at {w}x{h}: {}",
            m_pure.score
        );
        assert!(
            (m_cv.score - m_pure.score).abs() < 0.02,
            "score divergence at {w}x{h}: cv={} pure={}",
            m_cv.score,
            m_pure.score
        );
        let r = m_pure.rect.unwrap();
        assert!(
            (r.x - expected_rect.x).abs() <= 2 && (r.y - expected_rect.y).abs() <= 2,
            "pure resize rect mismatch at {w}x{h}: got {:?} expected {:?}",
            r,
            expected_rect
        );
    }
}

#[test]
fn custom_chrome_emulator_top_white_bar_1280x760_strips_to_exact_1280x720() {
    let w = 1280u32;
    let h = 760u32;
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    // Top 40px: light gray/white MuMu tab bar (~#f3f3f3) with small dark tab text accents
    for y in 0..40usize {
        for x in 0..(w as usize) {
            let idx = (y * w as usize + x) * 4;
            let is_accent = (100..160).contains(&x) && (12..24).contains(&y);
            rgba[idx] = if is_accent { 40 } else { 243 };
            rgba[idx + 1] = if is_accent { 40 } else { 243 };
            rgba[idx + 2] = if is_accent { 40 } else { 243 };
            rgba[idx + 3] = 255;
        }
    }
    // Rows 40..760: dark game title screen with bright content in the middle and dark bottom
    for y in 40..(h as usize) {
        for x in 0..(w as usize) {
            let idx = (y * w as usize + x) * 4;
            let val = if (160..660).contains(&y) { 64 } else { 5 };
            rgba[idx] = val;
            rgba[idx + 1] = val;
            rgba[idx + 2] = val;
            rgba[idx + 3] = 255;
        }
    }
    let frame = Frame::new("mumu-1280x760", w, h, rgba);
    let vp = maa_vision::detect_letterbox_viewport(&frame);
    assert_eq!(vp, Rect::new(0, 40, 1280, 720));
}

#[test]
fn custom_chrome_emulator_dark_theme_top_bar_1280x760_strips_to_exact_1280x720() {
    let w = 1280u32;
    let h = 760u32;
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    // Top 40px: dark-theme emulator titlebar (#141414 = RGB 20, in the 9..=23 band)
    for y in 0..40usize {
        for x in 0..(w as usize) {
            let idx = (y * w as usize + x) * 4;
            rgba[idx] = 20;
            rgba[idx + 1] = 20;
            rgba[idx + 2] = 20;
            rgba[idx + 3] = 255;
        }
    }
    // Rows 40..760: brighter lobby content below the dark titlebar
    for y in 40..(h as usize) {
        for x in 0..(w as usize) {
            let idx = (y * w as usize + x) * 4;
            rgba[idx] = 110;
            rgba[idx + 1] = 120;
            rgba[idx + 2] = 135;
            rgba[idx + 3] = 255;
        }
    }
    let frame = Frame::new("mumu-dark-1280x760", w, h, rgba);
    let vp = maa_vision::detect_letterbox_viewport(&frame);
    assert_eq!(vp, Rect::new(0, 40, 1280, 720));
}

#[test]
fn custom_chrome_emulator_dark_theme_top_bar_over_dark_loading_screen_1280x760() {
    let w = 1280u32;
    let h = 760u32;
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    // Top 40px: dark-theme emulator titlebar (#141414 = RGB 20)
    for y in 0..40usize {
        for x in 0..(w as usize) {
            let idx = (y * w as usize + x) * 4;
            rgba[idx] = 20;
            rgba[idx + 1] = 20;
            rgba[idx + 2] = 20;
            rgba[idx + 3] = 255;
        }
    }
    // Rows 40..760: dark Arknights loading screen (RGB 6,6,6) right below the titlebar
    for y in 40..(h as usize) {
        for x in 0..(w as usize) {
            let idx = (y * w as usize + x) * 4;
            rgba[idx] = 6;
            rgba[idx + 1] = 6;
            rgba[idx + 2] = 6;
            rgba[idx + 3] = 255;
        }
    }
    let frame = Frame::new("mumu-dark-over-dark-1280x760", w, h, rgba);
    let vp = maa_vision::detect_letterbox_viewport(&frame);
    assert_eq!(vp, Rect::new(0, 40, 1280, 720));
}
