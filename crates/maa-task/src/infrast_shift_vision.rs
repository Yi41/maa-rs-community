//! Multi-resolution PC/emulator vision bridge for [`crate::infrast_shift::InfrastShiftMachine`].
//!
//! Translates live RGBA [`Frame`]s (720p, 1080p, 1440p, 4K, 16:10 letterbox, 21:9 ultrawide,
//! or minimized `< 64x64` PC frames) into typed [`InfrastScreen`] observations plus mapped
//! source-frame facility click targets (`InfrastTargets`) using Milestone 2's dual-track vision
//! (`observe_resolved` + `ViewportTransform`) and fail-closed redline popup watchers.

use maa_controller::is_frame_all_black;
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_vision::{
    prepare_template_frame, PreparedTemplateFrame, MIN_USABLE_FRAME_HEIGHT, MIN_USABLE_FRAME_WIDTH,
};

use crate::infrast_shift::{BaseSnapshot, InfrastPopup, InfrastScreen, MAX_DRONES};
use crate::{fight_observe_prepared_cached, EngineContext, OcrCacheMap, TaskResolver};

/// Required dangerous/redline popup nodes checked before any RIIC base screen is accepted.
/// Missing or failing to evaluate any required watch node fails closed as `UnknownPopup`.
pub const INFRAST_WATCH_NODES: &[&str] = &[
    "UseStone",
    "StoneConfirm",
    "OfflineConfirm",
    "OfflineConfirmAfterBattle",
    "AbandonAction",
];

/// Mapped click rectangles in source-frame pixel coordinates for the RIIC overview screen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InfrastTargets {
    pub overview: Option<Rect>,
    pub control: Option<Rect>,
    pub dorm: Option<Rect>,
    pub office: Option<Rect>,
    pub reception: Option<Rect>,
    /// Detected for observability only — `InfrastShiftMachine` never evicts or modifies Training.
    pub training: Option<Rect>,
}

/// Complete vision observation produced from a live RGBA frame for `InfrastShift`.
#[derive(Debug, Clone, PartialEq)]
pub struct InfrastObservation {
    pub screen: InfrastScreen,
    pub targets: InfrastTargets,
    pub matched_node: Option<String>,
}

impl InfrastObservation {
    /// Upgrades a confirmed `OverviewReady` observation into `OverviewWithSnapshot(snapshot)`
    /// for the initial `ScanBase` tick of [`crate::infrast_shift::InfrastShiftMachine`].
    ///
    /// Non-overview screens (such as `TinyFrame`, `Popup`, or `Unknown`) are returned unchanged
    /// so safety guards are never bypassed.
    pub fn into_screen_with_snapshot(self, snapshot: BaseSnapshot) -> InfrastScreen {
        match self.screen {
            InfrastScreen::OverviewReady => InfrastScreen::OverviewWithSnapshot(snapshot),
            other => other,
        }
    }
}

/// Map a watched resource node name to a typed [`InfrastPopup`] redline/dialog category.
pub fn map_infrast_popup_node(node: &str) -> InfrastPopup {
    match node {
        "UseStone" | "StoneConfirm" => InfrastPopup::OriginitePrompt,
        "OfflineConfirm" | "OfflineConfirmAfterBattle" => InfrastPopup::Offline,
        _ => InfrastPopup::UnknownPopup,
    }
}

/// Parse an OCR drone counter string (e.g. `"180/200"`, `"200 / 200"`, `"145"`) into a
/// validated drone count in `0..=MAX_DRONES`.
pub fn parse_drone_count(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let head = trimmed.split('/').next()?.trim();
    if head.is_empty() || !head.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let val: u32 = head.parse().ok()?;
    (val <= MAX_DRONES).then_some(val)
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

fn try_observe_pair(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    nodes: (&str, &str),
    frame: &Frame,
    prepared: Option<&PreparedTemplateFrame<'_>>,
    ocr_cache: &mut Option<&mut OcrCacheMap>,
) -> Option<Rect> {
    try_observe_node(ctx, resolver, nodes.0, frame, prepared, ocr_cache)
        .or_else(|| try_observe_node(ctx, resolver, nodes.1, frame, prepared, ocr_cache))
}

/// Observe a live RGBA frame and classify it into an [`InfrastObservation`] suitable for
/// driving [`crate::infrast_shift::InfrastShiftMachine`].
///
/// Order of evaluation (strictly fail-closed):
/// 1. PC tiny/minimized window guard (`< 64x64` -> `InfrastScreen::TinyFrame`, zero vision work).
/// 2. Required dangerous/redline popup watcher (`INFRAST_WATCH_NODES`); any match or fatal
///    resolution/vision error fails closed as `InfrastScreen::Popup(...)`.
/// 3. RIIC overview confirmation (`InfrastEnteredFlag`) + mapped facility anchor rectangles.
/// 4. Fallback `InfrastScreen::Unknown`.
pub fn observe_infrast_frame(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
) -> InfrastObservation {
    // 1. PC tiny/minimized window guard
    if frame.width < MIN_USABLE_FRAME_WIDTH || frame.height < MIN_USABLE_FRAME_HEIGHT {
        return InfrastObservation {
            screen: InfrastScreen::TinyFrame {
                width: frame.width,
                height: frame.height,
            },
            targets: InfrastTargets::default(),
            matched_node: None,
        };
    }

    // 1b. PC all-black capture guard (e.g. Windows UAC / lock screen / fullscreen alt-tab):
    // treat as bounded transient pause without wasting OpenCV template calls.
    if is_frame_all_black(frame) {
        return InfrastObservation {
            screen: InfrastScreen::TinyFrame {
                width: 0,
                height: 0,
            },
            targets: InfrastTargets::default(),
            matched_node: Some("pc_black_frame_guard".to_string()),
        };
    }

    // Prepare letterbox/viewport transform and per-frame OCR cache once for all nodes on this frame.
    let prepared = prepare_template_frame(frame).ok();
    let prep = prepared.as_ref();
    let mut ocr_cache = OcrCacheMap::new();
    let mut cache_opt = Some(&mut ocr_cache);

    // 2. Required dangerous/redline popup watcher (strictly fail-closed)
    for &node in INFRAST_WATCH_NODES {
        let task = match resolver.resolve(node) {
            Ok(t) => t,
            Err(_) => {
                return InfrastObservation {
                    screen: InfrastScreen::Popup(InfrastPopup::UnknownPopup),
                    targets: InfrastTargets::default(),
                    matched_node: Some(node.to_string()),
                };
            }
        };
        let (obs, fatal) =
            fight_observe_prepared_cached(ctx, node, &task, frame, prep, &mut cache_opt);
        if fatal.is_some() {
            return InfrastObservation {
                screen: InfrastScreen::Popup(InfrastPopup::UnknownPopup),
                targets: InfrastTargets::default(),
                matched_node: Some(node.to_string()),
            };
        }
        if obs.result.matched {
            return InfrastObservation {
                screen: InfrastScreen::Popup(map_infrast_popup_node(node)),
                targets: InfrastTargets::default(),
                matched_node: Some(node.to_string()),
            };
        }
    }

    // 3. RIIC overview confirmation (`InfrastEnteredFlag`) + facility anchors
    if let Some(overview_rect) = try_observe_node(
        ctx,
        resolver,
        "InfrastEnteredFlag",
        frame,
        prep,
        &mut cache_opt,
    ) {
        let targets = InfrastTargets {
            overview: Some(overview_rect),
            control: try_observe_pair(
                ctx,
                resolver,
                ("InfrastControl", "InfrastControlMini"),
                frame,
                prep,
                &mut cache_opt,
            ),
            dorm: try_observe_pair(
                ctx,
                resolver,
                ("InfrastDorm", "InfrastDormMini"),
                frame,
                prep,
                &mut cache_opt,
            ),
            office: try_observe_pair(
                ctx,
                resolver,
                ("InfrastOffice", "InfrastOfficeMini"),
                frame,
                prep,
                &mut cache_opt,
            ),
            reception: try_observe_pair(
                ctx,
                resolver,
                ("InfrastReception", "InfrastReceptionMini"),
                frame,
                prep,
                &mut cache_opt,
            ),
            training: try_observe_pair(
                ctx,
                resolver,
                ("InfrastTraining", "InfrastTrainingMini"),
                frame,
                prep,
                &mut cache_opt,
            ),
        };
        return InfrastObservation {
            screen: InfrastScreen::OverviewReady,
            targets,
            matched_node: Some("InfrastEnteredFlag".to_string()),
        };
    }

    // 4. Unrecognized screen
    InfrastObservation {
        screen: InfrastScreen::Unknown {
            detail: format!("unmatched_infrast_frame_{}x{}", frame.width, frame.height),
        },
        targets: InfrastTargets::default(),
        matched_node: None,
    }
}
