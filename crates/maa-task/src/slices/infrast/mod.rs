use crate::slices::fight::*;
use crate::slices::mall::*;
use crate::slices::nav::*;
use crate::*;

mod collect;
mod inspect;

pub use collect::run_infrast_collect;
#[cfg(test)]
pub(crate) use collect::{
    infrast_build_exit_reward_obs, infrast_check_residual_notification,
    infrast_remaining_reward_task, infrast_reward_drawer_open, infrast_reward_matched_marker,
    infrast_reward_panel_confirmed,
};
#[cfg(test)]
pub(crate) use inspect::infrast_inspect_click_policy;
pub use inspect::run_infrast_inspect;

pub(crate) fn infrast_validate_exec_node(node: &str, task: &ResolvedTask) -> bool {
    match node {
        "InfrastEnteredFlag" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "InfrastOverview.png")
        }
        "InfrastControl" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "ControlCenter.png")
        }
        "InfrastControlMini" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "ControlCenterMini.png")
        }
        "InfrastDorm" => {
            task.algorithm == "MatchTemplate" && task.templates.iter().any(|t| t == "Dorm.png")
        }
        "InfrastDormMini" => {
            task.algorithm == "MatchTemplate" && task.templates.iter().any(|t| t == "DormMini.png")
        }
        "InfrastOffice" => {
            task.algorithm == "MatchTemplate" && task.templates.iter().any(|t| t == "Office.png")
        }
        "InfrastOfficeMini" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "OfficeMini.png")
        }
        "InfrastReception" => {
            task.algorithm == "MatchTemplate" && task.templates.iter().any(|t| t == "Reception.png")
        }
        "InfrastReceptionMini" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "ReceptionMini.png")
        }
        "InfrastTraining" => {
            task.algorithm == "MatchTemplate" && task.templates.iter().any(|t| t == "Training.png")
        }
        "InfrastTrainingMini" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "TrainingMini.png")
        }
        "InfrastRecycle" => {
            task.algorithm == "MatchTemplate" && task.templates.iter().any(|t| t == "Recycle.png")
        }
        "InfrastRecycleMini" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "RecycleMini.png")
        }
        "InfrastProcessing" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "InfrastProcessing.png")
        }
        "InfrastProcessingMini" => {
            task.algorithm == "MatchTemplate"
                && task
                    .templates
                    .iter()
                    .any(|t| t == "InfrastProcessingMini.png")
        }
        node if INFRASTRUCT_DANGER_NODES.contains(&node) => {
            task.algorithm == "MatchTemplate"
                && !task.templates.is_empty()
                && task.templates.iter().all(|t| !t.trim().is_empty())
        }
        _ => false,
    }
}

/// Popup nodes that must freeze `InfrastInspect` before any output is trusted. Every
/// match is fail-closed with zero clicks; even an `infrast:inspect` AutoAllow budget
/// cannot unlock a dangerous popup.
const INFRASTRUCT_DANGER_NODES: &[&str] = &[
    "OfflineConfirm",
    "PrtsErrorConfirm",
    "UseStone",
    "NoStone",
    "MedicineConfirm",
    "GachaConfirm",
    "RecruitNowConfirm",
    "RecruitRefreshConfirm",
];

const INFRASTRUCT_ROOM_GROUPS: &[(&str, &[&str])] = &[
    ("controlCenter", &["InfrastControl", "InfrastControlMini"]),
    ("dorm", &["InfrastDorm", "InfrastDormMini"]),
    ("office", &["InfrastOffice", "InfrastOfficeMini"]),
    ("reception", &["InfrastReception", "InfrastReceptionMini"]),
    ("training", &["InfrastTraining", "InfrastTrainingMini"]),
    ("recycle", &["InfrastRecycle", "InfrastRecycleMini"]),
    (
        "processing",
        &["InfrastProcessing", "InfrastProcessingMini"],
    ),
];

const INFRASTRUCT_REQUIRED_NODES: &[&str] = &[
    "InfrastEnteredFlag",
    "InfrastControl",
    "InfrastControlMini",
    "InfrastDorm",
    "InfrastDormMini",
    "InfrastOffice",
    "InfrastOfficeMini",
    "InfrastReception",
    "InfrastReceptionMini",
    "InfrastTraining",
    "InfrastTrainingMini",
    "InfrastRecycle",
    "InfrastRecycleMini",
    "InfrastProcessing",
    "InfrastProcessingMini",
    "OfflineConfirm",
    "PrtsErrorConfirm",
    "UseStone",
    "NoStone",
    "MedicineConfirm",
    "GachaConfirm",
    "RecruitNowConfirm",
    "RecruitRefreshConfirm",
];

fn infrast_validate_resource(resolver: &TaskResolver) -> Result<(), (String, String)> {
    for name in INFRASTRUCT_REQUIRED_NODES {
        match resolver.resolve(name) {
            Ok(task) => {
                if !infrast_validate_exec_node(name, &task) {
                    return Err((
                        (*name).to_string(),
                        format!(
                            "unsupported_feature/structural mismatch: node `{name}` no longer matches the Infrast slice safety contract"
                        ),
                    ));
                }
            }
            Err(e) => {
                return Err((
                    (*name).to_string(),
                    format!("resource node `{name}` unavailable: {}", e),
                ));
            }
        }
    }
    nav_validate_common(
        resolver,
        NAV_INFRAST_LOBBY_NODE,
        "Default/EnterInfrast.png",
        LOBBY_INFRAST_ROI,
    )?;
    Ok(())
}

pub(crate) fn infrast_watch_popups(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
) -> MallWatch {
    let prepared =
        if frame.width >= MIN_USABLE_FRAME_WIDTH && frame.height >= MIN_USABLE_FRAME_HEIGHT {
            prepare_template_frame(frame).ok()
        } else {
            None
        };
    for name in INFRASTRUCT_DANGER_NODES {
        let task = match resolver.resolve(name) {
            Ok(t) => t,
            Err(e) => {
                let msg = format!("watch node `{name}` unavailable: {}", e);
                return MallWatch::Fatal((*name).to_string(), mall_unknown_obs(msg.clone()), msg);
            }
        };
        let (obs, fatal) = mall_observe_prepared(ctx, name, &task, frame, prepared.as_ref());
        if let Some(f) = fatal {
            return MallWatch::Fatal((*name).to_string(), obs, f.message);
        }
        if obs.result.matched {
            return MallWatch::Matched((*name).to_string(), obs);
        }
    }
    MallWatch::Clear
}
