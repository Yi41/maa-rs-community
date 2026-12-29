//! Live fail-closed RIIC base snapshot reader and `ShiftOp` executor.
//!
//! Bridges [`crate::infrast_shift_driver::run_infrast_shift_live`] to real PC/emulator
//! surfaces using multi-resolution `ViewportTransform` coordinate mapping, `OcrEngine`,
//! upstream MAA RIIC resource nodes, and strict redline popup guards on every captured frame.

mod anchors;
mod execute;
mod snapshot;

pub use anchors::{
    default_room_capacity, facility_kind_from_room_id, resolve_facility_anchor,
    resolve_room_anchor, standard_153_room_anchors, standard_243_room_anchors,
    standard_252_room_anchors, standard_333_room_anchors, InfrastLiveConfig, InfrastRoiProfile,
    RIIC_CLEAR_BUTTON_ROI, RIIC_CONFIRM_BUTTON_RECT, RIIC_DRONE_MINUS_RECT, RIIC_DRONE_PLUS_RECT,
    RIIC_DRONE_ROI, RIIC_DRONE_SPEND_AMOUNT_ROI, RIIC_OPER_GRID_ROI, RIIC_RETURN_BUTTON_RECT,
    RIIC_STATIONED_PANEL_ROI,
};
pub use execute::execute_live_shift_op;
pub(crate) use snapshot::take_visible_targets_on_page;
pub use snapshot::{
    estimate_mood_bar_morale, find_operator_ocr_rect, parse_drone_spend_amount,
    parse_facility_kind_label, parse_morale_ratio, parse_room_snapshot_from_ocr,
    parse_room_snapshot_from_ocr_with_viewport, read_live_riic_snapshot,
};

#[cfg(test)]
mod tests;
