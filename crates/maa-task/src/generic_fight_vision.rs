//! Multi-resolution PC/emulator vision bridge for [`crate::generic_fight::GenericFightMachine`].
//!
//! Translates live RGBA [`Frame`]s (720p, 1080p, 1440p, 4K, 16:10 letterbox, 21:9 ultrawide,
//! or minimized `< 64x64` PC frames) into typed [`FightScreen`] observations plus mapped
//! source-frame click targets (`GenericFightTargets`) using Milestone 2's dual-track vision
//! (`observe_resolved` + `ViewportTransform`) and strict popup watchers (`fight_watch_popups`).

use maa_controller::is_frame_all_black;
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_vision::{
    prepare_template_frame, PreparedTemplateFrame, ViewportTransform, MIN_USABLE_FRAME_HEIGHT,
    MIN_USABLE_FRAME_WIDTH,
};

use maa_types::trace::OcrRegion;

use crate::generic_fight::{normalize_stage_code, validate_stage_code, FightPopup, FightScreen};
use crate::{
    fight_observe_prepared_cached, fight_ocr_read, fight_parse_cost, fight_parse_sanity_pair,
    fight_roi_from_array, fight_watch_popups_prepared_cached, EngineContext, FightWatch,
    OcrCacheMap, TaskResolver, FIGHT_SANITY_COST_ROI, FIGHT_SANITY_ROI, FIGHT_STAGE_TITLE_ROI,
};

/// Mapped click rectangles in source-frame pixel coordinates for the current observation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GenericFightTargets {
    pub start1: Option<Rect>,
    pub start2: Option<Rect>,
    pub level_up: Option<Rect>,
    pub settle_corner: Option<Rect>,
    pub medicine_confirm: Option<Rect>,
    pub terminal: Option<Rect>,
    pub last_battle: Option<Rect>,
    pub auto_deploy_toggle: Option<Rect>,
}

/// Complete vision observation passed into [`crate::generic_fight::GenericFightMachine::step`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenericFightObservation {
    pub screen: FightScreen,
    pub targets: GenericFightTargets,
    pub matched_node: Option<String>,
}

/// Map a watched resource node name to a typed [`FightPopup`] redline/dialog category.
pub fn map_popup_node(node: &str) -> FightPopup {
    match node {
        "UseStone" | "StoneConfirm" => FightPopup::UseStone,
        "NoStone" => FightPopup::NoStone,
        "UseMedicine" | "MedicineConfirm" => FightPopup::UseMedicine,
        "PrtsErrorConfirm" => FightPopup::PrtsError,
        "FightMissionFailed" => FightPopup::MissionFailed,
        "OfflineConfirm" | "OfflineConfirmAfterBattle" => FightPopup::Offline,
        "AbandonAction" => FightPopup::AbandonAction,
        _ => FightPopup::UnknownPopup,
    }
}

fn resolve_settle_corner_rect(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
    prepared: Option<&PreparedTemplateFrame<'_>>,
    ocr_cache: &mut Option<&mut OcrCacheMap>,
) -> Option<Rect> {
    let task = resolver.resolve("ClickCorner").ok()?;
    if task.algorithm == "JustReturn" {
        if task.action != "ClickRect" {
            return None;
        }
        let specific = task.specific_rect?;
        let vp = prepared
            .map(|p| *p.transform())
            .or_else(|| ViewportTransform::from_frame(frame).ok())?;
        return vp.baseline_rect_to_source_clamped(
            Rect::from_array(specific),
            frame.width as i32,
            frame.height as i32,
        );
    }
    try_observe_node(ctx, resolver, "ClickCorner", frame, prepared, ocr_cache)
}

fn try_observe_node(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    node: &str,
    frame: &Frame,
    prepared: Option<&PreparedTemplateFrame<'_>>,
    ocr_cache: &mut Option<&mut OcrCacheMap>,
) -> Option<Rect> {
    let task = resolver.resolve(node).ok()?;
    let (obs, fatal) = fight_observe_prepared_cached(ctx, node, &task, frame, prepared, ocr_cache);
    if fatal.is_some() || !obs.result.matched {
        return None;
    }
    obs.result.rect
}

/// Observe a live RGBA frame and classify it into a [`GenericFightObservation`] suitable for
/// driving [`crate::generic_fight::GenericFightMachine`].
///
/// Order of evaluation (strictly fail-closed):
/// 1. PC tiny/minimized window guard (`< 64x64` -> `FightScreen::TinyFrame`, zero vision work).
/// 2. Global dangerous popup & Originite redline watcher (`fight_watch_popups`).
/// 3. Settlement / level-up / squad-confirm / in-battle / stage-detail recognition.
pub fn observe_generic_fight_frame(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
) -> GenericFightObservation {
    // 1. PC tiny/minimized window guard
    if frame.width < MIN_USABLE_FRAME_WIDTH || frame.height < MIN_USABLE_FRAME_HEIGHT {
        return GenericFightObservation {
            screen: FightScreen::TinyFrame {
                width: frame.width,
                height: frame.height,
            },
            targets: GenericFightTargets::default(),
            matched_node: None,
        };
    }

    // 1b. PC all-black capture guard (e.g. Windows UAC / lock screen / fullscreen alt-tab):
    // treat as bounded transient pause without wasting OpenCV template calls.
    if is_frame_all_black(frame) {
        return GenericFightObservation {
            screen: FightScreen::TinyFrame {
                width: 0,
                height: 0,
            },
            targets: GenericFightTargets::default(),
            matched_node: Some("pc_black_frame_guard".to_string()),
        };
    }

    // Prepare letterbox/viewport transform and per-frame OCR cache once for all nodes on this frame.
    let prepared = prepare_template_frame(frame).ok();
    let prep = prepared.as_ref();
    let mut ocr_cache = OcrCacheMap::new();
    let mut cache_opt = Some(&mut ocr_cache);

    // 2. Global dangerous/redline popup watcher (runs before any screen click target is accepted)
    match fight_watch_popups_prepared_cached(ctx, resolver, frame, prep, &mut cache_opt) {
        FightWatch::Matched(node, _obs) => {
            let popup = map_popup_node(&node);
            let mut targets = GenericFightTargets::default();
            if popup == FightPopup::UseMedicine {
                targets.medicine_confirm = try_observe_node(
                    ctx,
                    resolver,
                    "MedicineConfirm",
                    frame,
                    prep,
                    &mut cache_opt,
                );
            }
            return GenericFightObservation {
                screen: FightScreen::Popup(popup),
                targets,
                matched_node: Some(node),
            };
        }
        FightWatch::Fatal(node, _obs, _msg) => {
            return GenericFightObservation {
                screen: FightScreen::Popup(FightPopup::UnknownPopup),
                targets: GenericFightTargets::default(),
                matched_node: Some(node),
            };
        }
        FightWatch::Clear => {}
    }

    // 3. Level-up popup
    if let Some(rect) = try_observe_node(ctx, resolver, "CheckLevelUp", frame, prep, &mut cache_opt)
    {
        return GenericFightObservation {
            screen: FightScreen::LevelUpPopup,
            targets: GenericFightTargets {
                level_up: Some(rect),
                ..Default::default()
            },
            matched_node: Some("CheckLevelUp".to_string()),
        };
    }

    // 4. Battle settlement (`EndOfAction` + `ClickCorner`)
    if try_observe_node(ctx, resolver, "EndOfAction", frame, prep, &mut cache_opt).is_some() {
        let corner = resolve_settle_corner_rect(ctx, resolver, frame, prep, &mut cache_opt);
        return GenericFightObservation {
            screen: FightScreen::ResultSettlement,
            targets: GenericFightTargets {
                settle_corner: corner,
                ..Default::default()
            },
            matched_node: Some("EndOfAction".to_string()),
        };
    }

    // 5. Squad confirmation (`StartButton2`)
    if let Some(rect) = try_observe_node(ctx, resolver, "StartButton2", frame, prep, &mut cache_opt)
    {
        return GenericFightObservation {
            screen: FightScreen::SquadConfirm {
                start_button2_visible: true,
            },
            targets: GenericFightTargets {
                start2: Some(rect),
                ..Default::default()
            },
            matched_node: Some("StartButton2".to_string()),
        };
    }

    // 6. In-battle (`PRTS1` / `PrtsStillLoading`)
    if try_observe_node(
        ctx,
        resolver,
        "PrtsStillLoading",
        frame,
        prep,
        &mut cache_opt,
    )
    .is_some()
    {
        return GenericFightObservation {
            screen: FightScreen::InBattle { loading: true },
            targets: GenericFightTargets::default(),
            matched_node: Some("PrtsStillLoading".to_string()),
        };
    }
    if try_observe_node(ctx, resolver, "PRTS1", frame, prep, &mut cache_opt).is_some() {
        return GenericFightObservation {
            screen: FightScreen::InBattle { loading: false },
            targets: GenericFightTargets::default(),
            matched_node: Some("PRTS1".to_string()),
        };
    }

    // 7. Stage detail (`StartButton1` + PRTS proxy + OCR stage/sanity/cost)
    if let Some(start1_rect) =
        try_observe_node(ctx, resolver, "StartButton1", frame, prep, &mut cache_opt)
    {
        let auto_deploy_enabled = try_observe_node(
            ctx,
            resolver,
            "UsePrtsSuccessCheck",
            frame,
            prep,
            &mut cache_opt,
        )
        .is_some();

        let stage_code = if ctx.ocr.is_some() {
            let (obs, fatal) =
                fight_ocr_read(ctx, &[], fight_roi_from_array(FIGHT_STAGE_TITLE_ROI), frame);
            if fatal.is_none() {
                obs.result
                    .ocr
                    .as_ref()
                    .map(|o| extract_stage_code_from_ocr_regions(&o.regions))
                    .unwrap_or_default()
            } else {
                String::new()
            }
        } else {
            String::new()
        };

        let (current_sanity, max_sanity) = if ctx.ocr.is_some() {
            let (obs, fatal) =
                fight_ocr_read(ctx, &[], fight_roi_from_array(FIGHT_SANITY_ROI), frame);
            if fatal.is_none() {
                obs.result
                    .ocr
                    .as_ref()
                    .and_then(|o| fight_parse_sanity_pair(&o.regions))
                    .unwrap_or((0, 0))
            } else {
                (0, 0)
            }
        } else {
            (0, 0)
        };

        let stage_cost = if ctx.ocr.is_some() {
            let (obs, fatal) =
                fight_ocr_read(ctx, &[], fight_roi_from_array(FIGHT_SANITY_COST_ROI), frame);
            if fatal.is_none() {
                obs.result
                    .ocr
                    .as_ref()
                    .and_then(|o| fight_parse_cost(&o.regions))
                    .unwrap_or(0)
            } else {
                0
            }
        } else {
            0
        };

        let auto_deploy_toggle = if !auto_deploy_enabled {
            try_observe_node(ctx, resolver, "UsePrts", frame, prep, &mut cache_opt)
        } else {
            None
        };

        return GenericFightObservation {
            screen: FightScreen::StageDetail {
                stage_code,
                current_sanity,
                max_sanity,
                stage_cost,
                auto_deploy_enabled,
                start_button_visible: true,
            },
            targets: GenericFightTargets {
                start1: Some(start1_rect),
                auto_deploy_toggle,
                ..Default::default()
            },
            matched_node: Some("StartButton1".to_string()),
        };
    }

    // 8. Combat Terminal (`GoLastBattle`) -> quick jump to last played stage
    if let Some(last_battle_rect) =
        try_observe_node(ctx, resolver, "GoLastBattle", frame, prep, &mut cache_opt)
    {
        return GenericFightObservation {
            screen: FightScreen::Terminal,
            targets: GenericFightTargets {
                last_battle: Some(last_battle_rect),
                ..Default::default()
            },
            matched_node: Some("GoLastBattle".to_string()),
        };
    }

    // 9. Main Lobby (`TerminalDefault`) -> open Combat Terminal
    // Resolve `UiTheme/Default/Terminal.png` explicitly because the basename `Terminal.png`
    // collides with `QuickSwitch/Terminal.png` in the merged upstream resource tree.
    let (terminal_obs, terminal_fatal) =
        crate::slices::nav::fight_observe_terminal_entry(ctx, frame);
    if terminal_fatal.is_none() && terminal_obs.result.matched {
        if let Some(terminal_rect) = terminal_obs.result.rect {
            return GenericFightObservation {
                screen: FightScreen::Lobby,
                targets: GenericFightTargets {
                    terminal: Some(terminal_rect),
                    ..Default::default()
                },
                matched_node: Some("TerminalDefault".to_string()),
            };
        }
    }

    GenericFightObservation {
        screen: FightScreen::Unknown {
            detail: format!("unmatched_frame_{}x{}", frame.width, frame.height),
        },
        targets: GenericFightTargets::default(),
        matched_node: None,
    }
}

const STAGE_HEADER_PREFIXES: &[&str] = &["OPERATION", "PERATION", "ERATION", "RATION", "ATION"];

/// Extract a stage code from multi-box OCR output on `FIGHT_STAGE_TITLE_ROI`.
///
/// Prefers an individual region (or prefix-stripped region) that validates as a stage code,
/// and falls back to joining all non-empty regions so split headers like `["OPERATION", "1-7"]`
/// or `["CE-", "6"]` still match via [`crate::generic_fight::stage_text_matches`].
pub(crate) fn extract_stage_code_from_ocr_regions(regions: &[OcrRegion]) -> String {
    let mut best_valid: Option<(f64, String)> = None;
    for region in regions {
        let trimmed = region.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let score = if region.score.is_finite() {
            region.score
        } else {
            0.0
        };
        let norm = normalize_stage_code(trimmed);
        let mut candidate = None;
        for prefix in STAGE_HEADER_PREFIXES {
            if let Some(rest) = norm.strip_prefix(prefix) {
                if validate_stage_code(rest).is_ok() {
                    candidate = Some(rest.to_string());
                    break;
                }
            }
        }
        if candidate.is_none() && validate_stage_code(&norm).is_ok() {
            candidate = Some(norm);
        }
        if let Some(code) = candidate {
            if best_valid.as_ref().is_none_or(|(s, _)| score > *s) {
                best_valid = Some((score, code));
            }
        }
    }
    if let Some((_, code)) = best_valid {
        return code;
    }

    let mut ordered: Vec<&OcrRegion> = regions
        .iter()
        .filter(|r| !r.text.trim().is_empty())
        .collect();
    ordered.sort_by_key(|r| (r.rect.y, r.rect.x));
    ordered
        .into_iter()
        .map(|r| r.text.trim())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod stage_title_ocr_tests {
    use super::*;
    use crate::generic_fight::stage_text_matches;

    fn mk_region(text: &str, x: i32, y: i32, score: f64) -> OcrRegion {
        OcrRegion {
            text: text.to_string(),
            score,
            rect: Rect::new(x, y, 80, 24),
        }
    }

    #[test]
    fn extract_stage_code_handles_multiline_and_split_boxes() {
        let multiline = vec![
            mk_region("OPERATION", 10, 10, 0.99),
            mk_region("1-7", 10, 40, 0.95),
        ];
        let code = extract_stage_code_from_ocr_regions(&multiline);
        assert_eq!(code, "1-7");
        assert!(stage_text_matches(&code, "1-7"));

        let prefixed = vec![
            mk_region("EPISODE 01", 10, 10, 0.99),
            mk_region("OPERATION PR-A-2", 10, 40, 0.93),
        ];
        let code2 = extract_stage_code_from_ocr_regions(&prefixed);
        assert_eq!(code2, "PR-A-2");
        assert!(stage_text_matches(&code2, "PR-A-2"));

        let split = vec![
            mk_region("OPERATION", 10, 10, 0.99),
            mk_region("CE-", 10, 40, 0.91),
            mk_region("6", 60, 40, 0.90),
        ];
        let code3 = extract_stage_code_from_ocr_regions(&split);
        assert!(stage_text_matches(&code3, "CE-6"), "got `{code3}`");

        assert_eq!(extract_stage_code_from_ocr_regions(&[]), "");
    }
}
