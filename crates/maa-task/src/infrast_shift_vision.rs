//! Multi-resolution PC/emulator vision bridge for [`crate::infrast_shift::InfrastShiftMachine`].
//!
//! Translates live RGBA [`Frame`]s (720p, 1080p, 1440p, 4K, 16:10 letterbox, 21:9 ultrawide,
//! or minimized `< 64x64` PC frames) into typed [`InfrastScreen`] observations plus mapped
//! source-frame facility click targets (`InfrastTargets`) using Milestone 2's dual-track vision
//! (`observe_resolved` + `ViewportTransform`) and fail-closed redline popup watchers.

use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_vision::{MIN_USABLE_FRAME_HEIGHT, MIN_USABLE_FRAME_WIDTH};

use crate::infrast_shift::{BaseSnapshot, InfrastPopup, InfrastScreen, MAX_DRONES};
use crate::{fight_observe, EngineContext, TaskResolver};

/// Required dangerous/redline popup nodes checked before any RIIC base screen is accepted.
/// Missing or failing to evaluate any required watch node fails closed as `UnknownPopup`.
pub const INFRAST_WATCH_NODES: &[&str] = &[
    "UseStone",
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
) -> Option<Rect> {
    let task = resolver.resolve(node).ok()?;
    let (obs, fatal) = fight_observe(ctx, node, &task, frame);
    if fatal.is_some() || !obs.result.matched {
        return None;
    }
    obs.result.rect
}

fn try_observe_pair(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    primary: &str,
    fallback: &str,
    frame: &Frame,
) -> Option<Rect> {
    try_observe_node(ctx, resolver, primary, frame)
        .or_else(|| try_observe_node(ctx, resolver, fallback, frame))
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
        let (obs, fatal) = fight_observe(ctx, node, &task, frame);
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
    if let Some(overview_rect) = try_observe_node(ctx, resolver, "InfrastEnteredFlag", frame) {
        let targets = InfrastTargets {
            overview: Some(overview_rect),
            control: try_observe_pair(ctx, resolver, "InfrastControl", "InfrastControlMini", frame),
            dorm: try_observe_pair(ctx, resolver, "InfrastDorm", "InfrastDormMini", frame),
            office: try_observe_pair(ctx, resolver, "InfrastOffice", "InfrastOfficeMini", frame),
            reception: try_observe_pair(
                ctx,
                resolver,
                "InfrastReception",
                "InfrastReceptionMini",
                frame,
            ),
            training: try_observe_pair(
                ctx,
                resolver,
                "InfrastTraining",
                "InfrastTrainingMini",
                frame,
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
