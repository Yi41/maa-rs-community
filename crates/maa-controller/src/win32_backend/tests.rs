use super::*;

#[test]
fn window_selector_matches_title_rejects_recycled_hwnd_with_different_title() {
    let sel = Win32WindowSelector::parse("Arknights").unwrap();
    assert!(sel.matches_title("Arknights - MuMu Player 12"));
    assert!(sel.matches_title("arknights"));
    assert!(!sel.matches_title("Notepad"));
    assert!(!sel.matches_title(""));

    let hwnd_sel = Win32WindowSelector::parse("hwnd:0x1234").unwrap();
    assert!(hwnd_sel.matches_title("Any Title"));
}

#[test]
fn sticky_capture_strategy_switches_on_black_fallback_and_recovers() {
    let mut s = Win32CaptureStrategy::default();
    assert_eq!(s, Win32CaptureStrategy::PrintWindowFirst);

    // PrintWindow succeeds non-black -> stay PrintWindowFirst
    s.record_outcome(true, false, false, true);
    assert_eq!(s, Win32CaptureStrategy::PrintWindowFirst);

    // PrintWindow returns black, BitBlt succeeds non-black -> stick to BitBltFirst
    s.record_outcome(true, true, true, false);
    assert_eq!(s, Win32CaptureStrategy::BitBltFirst);

    // BitBlt continues clean -> stay BitBltFirst
    s.record_outcome(false, true, true, false);
    assert_eq!(s, Win32CaptureStrategy::BitBltFirst);

    // BitBlt returns black (e.g. window occluded), PrintWindow succeeds clean -> recover to PrintWindowFirst
    s.record_outcome(true, false, true, true);
    assert_eq!(s, Win32CaptureStrategy::PrintWindowFirst);
    // Both PrintWindow and window BitBlt black, desktop DC clean -> stick to DesktopBitBltFirst
    s.record_outcome_with_desktop(true, true, true, true, true, false);
    assert_eq!(s, Win32CaptureStrategy::DesktopBitBltFirst);
    // Desktop DC stays clean -> stay DesktopBitBltFirst
    s.record_outcome_with_desktop(false, true, false, true, true, false);
    assert_eq!(s, Win32CaptureStrategy::DesktopBitBltFirst);
    // Desktop DC fails/black, PrintWindow recovers clean -> back to PrintWindowFirst
    s.record_outcome_with_desktop(true, false, false, true, false, true);
    assert_eq!(s, Win32CaptureStrategy::PrintWindowFirst);
}

#[test]
fn unresponsive_printwindow_skip_preserves_sticky_capture_strategy() {
    let mut strategy = Win32CaptureStrategy::PrintWindowFirst;
    // This outcome would normally downgrade PrintWindowFirst to BitBltFirst.
    apply_capture_strategy_outcome(&mut strategy, true, (false, true, true, false, false, true));
    assert_eq!(strategy, Win32CaptureStrategy::PrintWindowFirst);

    let mut strategy = Win32CaptureStrategy::BitBltFirst;
    // This outcome would normally switch BitBltFirst to DesktopBitBltFirst.
    apply_capture_strategy_outcome(&mut strategy, true, (true, true, false, true, true, false));
    assert_eq!(strategy, Win32CaptureStrategy::BitBltFirst);

    // When PrintWindow actually ran, the same outcome updates the sticky strategy normally.
    apply_capture_strategy_outcome(&mut strategy, false, (true, true, false, true, true, false));
    assert_eq!(strategy, Win32CaptureStrategy::DesktopBitBltFirst);
}

#[test]
fn ensure_windows_dpi_awareness_is_idempotent() {
    let first = ensure_windows_dpi_awareness();
    let second = ensure_windows_dpi_awareness();
    assert_eq!(first, second);
}

#[test]
fn selector_parses_hwnd_hex_decimal_and_title() {
    assert_eq!(
        Win32WindowSelector::parse("hwnd:0x1A04").unwrap(),
        Win32WindowSelector::Hwnd(0x1A04)
    );
    assert_eq!(
        Win32WindowSelector::parse("HWND:4096").unwrap(),
        Win32WindowSelector::Hwnd(4096)
    );
    assert_eq!(
        Win32WindowSelector::parse("title:Arknights").unwrap(),
        Win32WindowSelector::Title("Arknights".to_string())
    );
    assert_eq!(
        Win32WindowSelector::parse("明日方舟").unwrap(),
        Win32WindowSelector::Title("明日方舟".to_string())
    );
    assert!(Win32WindowSelector::parse("").is_err());
    assert!(Win32WindowSelector::parse("hwnd:0").is_err());
    assert!(Win32WindowSelector::parse("hwnd:nothex").is_err());
}

#[test]
fn select_window_prefers_exact_title_and_ignores_hidden_or_zero_size() {
    let candidates = vec![
        Win32WindowCandidate {
            hwnd: 1,
            title: "Arknights".into(),
            visible: false,
            client_width: 1920,
            client_height: 1080,
        },
        Win32WindowCandidate {
            hwnd: 2,
            title: "Arknights Launcher".into(),
            visible: true,
            client_width: 1280,
            client_height: 720,
        },
        Win32WindowCandidate {
            hwnd: 3,
            title: "Arknights".into(),
            visible: true,
            client_width: 1920,
            client_height: 1080,
        },
    ];
    let exact =
        select_window(&candidates, &Win32WindowSelector::Title("arknights".into())).unwrap();
    assert_eq!(exact.hwnd, 3);

    let sub = select_window(&candidates, &Win32WindowSelector::Title("launcher".into())).unwrap();
    assert_eq!(sub.hwnd, 2);

    let by_hwnd = select_window(&candidates, &Win32WindowSelector::Hwnd(1)).unwrap();
    assert_eq!(by_hwnd.hwnd, 1);
}

#[test]
fn virtual_desktop_normalization_handles_negative_multi_monitor_and_rejects_oob() {
    let bounds = VirtualDesktopBounds {
        left: -1920,
        top: 0,
        width: 3840,
        height: 1080,
    };
    assert_eq!(
        normalize_virtual_desktop_point(-1920, 0, bounds),
        Some((0, 0))
    );
    assert_eq!(
        normalize_virtual_desktop_point(1919, 1079, bounds),
        Some((65535, 65535))
    );
    let mid = normalize_virtual_desktop_point(0, 540, bounds).unwrap();
    assert!((mid.0 - 32768).abs() <= 20);
    assert!((mid.1 - 32768).abs() <= 40);

    // Out-of-bounds rejected fail-closed
    assert_eq!(normalize_virtual_desktop_point(-1921, 0, bounds), None);
    assert_eq!(normalize_virtual_desktop_point(1920, 0, bounds), None);
    assert_eq!(normalize_virtual_desktop_point(0, 1080, bounds), None);
}

#[test]
fn bgra_top_down_conversion_swaps_channels_and_sets_opaque_alpha() {
    let bgra = vec![10, 20, 30, 0, 40, 50, 60, 128];
    let rgba = bgra_top_down_to_rgba(&bgra, 2, 1).unwrap();
    assert_eq!(rgba, vec![30, 20, 10, 255, 60, 50, 40, 255]);
    assert!(bgra_top_down_to_rgba(&bgra, 3, 1).is_err());
    assert!(bgra_top_down_to_rgba(&[], 0, 1).is_err());
}

#[test]
fn drag_interpolation_and_vk_mapping_work() {
    let steps = interpolate_drag_steps((100, 200), (500, 200), 160);
    assert_eq!(steps.len(), 10);
    assert_eq!(steps.last().unwrap().0, (500, 200));

    assert_eq!(map_key_to_vk("Escape"), Some(0x1B));
    assert_eq!(map_key_to_vk("space"), Some(0x20));
    assert_eq!(map_key_to_vk("a"), Some(0x41));
    assert_eq!(map_key_to_vk("F12"), Some(0x7B));
    assert_eq!(map_key_to_vk("unknown_key"), None);
}

#[test]
fn input_mode_parsing_and_client_lparam_packing_fail_closed() {
    assert_eq!(
        parse_pc_input_mode(None).unwrap(),
        PcInputMode::ForegroundOnly
    );
    assert_eq!(
        parse_pc_input_mode(Some("")).unwrap(),
        PcInputMode::ForegroundOnly
    );
    assert_eq!(
        parse_pc_input_mode(Some("foreground")).unwrap(),
        PcInputMode::ForegroundOnly
    );
    assert_eq!(
        parse_pc_input_mode(Some("send_input")).unwrap(),
        PcInputMode::ForegroundOnly
    );
    assert_eq!(
        parse_pc_input_mode(Some("background")).unwrap(),
        PcInputMode::BackgroundSupported
    );
    assert_eq!(
        parse_pc_input_mode(Some("post_message")).unwrap(),
        PcInputMode::BackgroundSupported
    );
    assert_eq!(
        parse_pc_input_mode(Some("auto")).unwrap(),
        PcInputMode::AutoFallback
    );
    assert_eq!(
        parse_pc_input_mode(Some("AUTO_FALLBACK")).unwrap(),
        PcInputMode::AutoFallback
    );
    assert_eq!(
        parse_pc_input_mode(Some("invalid_mode")).unwrap_err().code,
        MaaCode::InvalidParams
    );

    assert_eq!(pack_win32_client_lparam(0, 0), Some(0));
    assert_eq!(
        pack_win32_client_lparam(640, 360),
        Some(((360u32 << 16) | 640u32) as isize)
    );
    assert_eq!(pack_win32_client_lparam(-1, 100), None);
    assert_eq!(pack_win32_client_lparam(100, -5), None);
    assert_eq!(pack_win32_client_lparam(40_000, 100), None);
}

#[test]
fn bgra_top_down_into_rgba_reuses_buffer_across_sizes() {
    let mut buf = Vec::new();
    let bgra_1 = [10u8, 20, 30, 0, 40, 50, 60, 0];
    bgra_top_down_into_rgba(&bgra_1, 2, 1, &mut buf).unwrap();
    assert_eq!(buf, vec![30, 20, 10, 255, 60, 50, 40, 255]);

    let bgra_2 = [1u8, 2, 3, 0];
    bgra_top_down_into_rgba(&bgra_2, 1, 1, &mut buf).unwrap();
    assert_eq!(buf, vec![3, 2, 1, 255]);
    assert!(buf.capacity() >= 8);
}

#[test]
fn select_embedded_render_child_picks_16_9_canvas_under_mumu_titlebar() {
    let children = vec![
        Win32ChildCandidate {
            hwnd: 0x101,
            rel_x: 0,
            rel_y: 0,
            width: 1280,
            height: 40,
            visible: true,
        },
        Win32ChildCandidate {
            hwnd: 0x202,
            rel_x: 0,
            rel_y: 40,
            width: 1280,
            height: 720,
            visible: true,
        },
    ];
    let picked = select_embedded_render_child(1280, 760, &children).expect("render child");
    assert_eq!(picked.hwnd, 0x202);
    assert_eq!(
        (picked.rel_x, picked.rel_y, picked.width, picked.height),
        (0, 40, 1280, 720)
    );

    // Exact 16:9 parent never swaps to a child.
    assert!(select_embedded_render_child(1280, 720, &children).is_none());
}

#[test]
fn crop_rgba_subrect_extracts_exact_render_canvas() {
    let mut rgba = vec![0u8; 4 * 6 * 4];
    for y in 2..6 {
        for x in 0..4 {
            let idx = (y * 4 + x) * 4;
            rgba[idx] = 99;
            rgba[idx + 3] = 255;
        }
    }
    let f = Frame::new("f1", 4, 6, rgba);
    let cropped = crop_rgba_subrect(f, 0, 2, 4, 4);
    assert_eq!((cropped.width, cropped.height), (4, 4));
    assert_eq!(cropped.rgba.len(), 4 * 4 * 4);
    assert!(cropped
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .all(|px| px[0] == 99 && px[3] == 255));
}

#[test]
fn uipi_elevation_evaluation_detects_mismatch_and_allows_compatible() {
    assert_eq!(
        evaluate_uipi_elevation(true, Some(true), false),
        UipiElevationStatus::Compatible
    );
    assert_eq!(
        evaluate_uipi_elevation(true, None, true),
        UipiElevationStatus::Compatible
    );
    assert_eq!(
        evaluate_uipi_elevation(false, Some(false), false),
        UipiElevationStatus::Compatible
    );
    assert_eq!(
        evaluate_uipi_elevation(false, Some(true), false),
        UipiElevationStatus::TargetElevatedMismatch
    );
    assert_eq!(
        evaluate_uipi_elevation(false, None, true),
        UipiElevationStatus::TargetElevatedMismatch
    );
    assert_eq!(
        evaluate_uipi_elevation(false, None, false),
        UipiElevationStatus::Unknown
    );
    let msg = uipi_mismatch_message(crate::pc_window::PcInputMode::BackgroundSupported);
    assert!(msg.contains("PostMessageW"));
    assert!(msg.contains("Administrator"));
}

#[test]
fn f_p2_031_crop_rgba_subrect_preserves_timestamp_and_session_metadata() {
    let mut f = Frame::new("f-meta", 4, 6, vec![77u8; 4 * 6 * 4])
        .with_timestamp("2026-12-26T12:00:00Z")
        .with_frame_index(42)
        .with_dpi_scale(1.5)
        .with_health_flags(vec!["hdr".to_string()]);
    f.timebase = maa_types::frame::FrameTimebase::WallClock;
    f.media_pts_ns = Some(9_876_543_210);

    let cropped = crop_rgba_subrect(f, 0, 2, 4, 4);
    assert_eq!((cropped.width, cropped.height), (4, 4));
    assert_eq!(cropped.id, "f-meta");
    assert_eq!(cropped.captured_at, "2026-12-26T12:00:00Z");
    assert_eq!(cropped.frame_index, Some(42));
    assert_eq!(cropped.dpi_scale, Some(1.5));
    assert_eq!(cropped.health_flags, vec!["hdr".to_string()]);
    assert_eq!(cropped.timebase, maa_types::frame::FrameTimebase::WallClock);
    assert_eq!(cropped.media_pts_ns, Some(9_876_543_210));
}

#[test]
fn f_p2_032_gdi_handle_validator_rejects_null_and_hgdi_error() {
    assert!(is_invalid_gdi_handle_addr(0));
    assert!(is_invalid_gdi_handle_addr((-1_isize) as usize));
    assert!(is_invalid_gdi_handle_addr(usize::MAX));
    assert!(!is_invalid_gdi_handle_addr(0x1234));
}

#[test]
fn f_p2_033_hwnd_selector_updates_cache_and_resets_sticky_capture_strategy() {
    let mut cache: Option<(String, usize)> = None;
    let mut strategy = Win32CaptureStrategy::DesktopBitBltFirst;

    // First hwnd populates cache and resets strategy to PrintWindowFirst.
    assert!(update_cached_hwnd_and_strategy(
        &mut cache,
        &mut strategy,
        "hwnd:0x100",
        0x100
    ));
    assert_eq!(cache, Some(("hwnd:0x100".to_string(), 0x100)));
    assert_eq!(strategy, Win32CaptureStrategy::PrintWindowFirst);

    // Same hwnd keeps learned sticky strategy.
    strategy = Win32CaptureStrategy::BitBltFirst;
    assert!(!update_cached_hwnd_and_strategy(
        &mut cache,
        &mut strategy,
        "hwnd:0x100",
        0x100
    ));
    assert_eq!(strategy, Win32CaptureStrategy::BitBltFirst);

    // Switching to another explicit hwnd resets sticky strategy to PrintWindowFirst.
    assert!(update_cached_hwnd_and_strategy(
        &mut cache,
        &mut strategy,
        "hwnd:0x200",
        0x200
    ));
    assert_eq!(cache, Some(("hwnd:0x200".to_string(), 0x200)));
    assert_eq!(strategy, Win32CaptureStrategy::PrintWindowFirst);
}

#[test]
fn f_p2_034_drag_propagates_move_error_releases_button_and_combines_leftup_flags() {
    // Mid-drag error stops further moves, still triggers button release, and returns Err.
    let mut moves = Vec::new();
    let mut released = false;
    let err = run_drag_steps_with_release(
        [1, 2, 3],
        |step| {
            moves.push(step);
            if step == 2 {
                Err("mid-drag move failed".to_string())
            } else {
                Ok(())
            }
        },
        || {
            released = true;
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(err, "mid-drag move failed");
    assert_eq!(moves, vec![1, 2]);
    assert!(
        released,
        "mouse button must still be released on mid-drag error"
    );

    // Foreground LEFTUP must retain MOVE|ABSOLUTE|VIRTUALDESK bits so Win32 honors (tx, ty).
    let move_flags = 0x0001 | 0x8000 | 0x4000;
    let left_up = 0x0004;
    let combined = combine_absolute_mouse_up_flags(move_flags, left_up);
    assert_eq!(combined, move_flags | left_up);
    assert_ne!(combined & move_flags, 0);
    assert_ne!(combined & left_up, 0);
}
