mod detail;
mod helpers;
mod runner;

pub(crate) use detail::{
    mall_card_has_discount_tag, mall_card_obs_params, mall_card_rect_to_source, mall_norm_name,
    mall_ocr_roi_obs_with_list, mall_parse_credit, mall_template_roi_obs,
};
#[cfg(test)]
pub(crate) use detail::{
    mall_overview_should_scan_candidates, mall_select_candidate_for_balance,
    mall_should_block_sold_out,
};
pub(crate) use helpers::{
    mall_blocked_outcome, mall_cancel_outcome, mall_candidates, mall_capture_frame,
    mall_completed_outcome, mall_emit_matched, mall_error_outcome, mall_execute_action,
    mall_failed_outcome, mall_observe, mall_observe_prepared, mall_resolve_or_error,
    mall_unknown_obs, mall_watch_popups, MallWatch, MALL_CARD_COLS, MALL_CARD_ROWS, MALL_CARD_SIZE,
    MALL_DETAIL_CURRENCY_ROI, MALL_DETAIL_NAME_ROI, MALL_DETAIL_PRICE_ROI, MALL_INPUT_CAPABILITY,
    MALL_POLL_MS, MALL_PURCHASE_MAX_WAIT_MS,
};
#[cfg(test)]
pub(crate) use runner::mall_credit_tab_should_poll;
pub(crate) use runner::mall_navigate_to_credit_store;
pub use runner::{run_mall_buy_credit, run_mall_inspect};
