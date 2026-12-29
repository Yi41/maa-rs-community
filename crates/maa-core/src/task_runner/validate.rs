//! Task parameter validation rules for `CoreService`.

use super::*;

impl CoreService {
    pub(super) fn validate_task_params(task_type: &str, params: &Value) -> Result<(), MaaError> {
        let obj = params.as_object().ok_or_else(|| {
            MaaError::new(MaaCode::InvalidParams, "task params must be an object")
        })?;
        match task_type {
            "FightStart" => {
                let allowed = [
                    "max_runs",
                    "plan_id",
                    "plan_hash",
                    "stage",
                    "sanity_cost",
                    "sanity_floor",
                    "checkpoint_run_id",
                ];
                for key in obj.keys() {
                    if !allowed.contains(&key.as_str()) {
                        return Err(MaaError::new(
                            MaaCode::InvalidParams,
                            format!(
                                "unsupported_capability: FightStart accepts only fixed-stage plan metadata keys; rejected `{key}` in {params}"
                            ),
                        )
                        .context(json!({
                            "reason_code": "unsupported_capability",
                            "task_type": task_type,
                            "supported_params": allowed,
                        })));
                    }
                }
                if let Some(v) = obj.get("max_runs") {
                    if v.as_u64() != Some(1) {
                        return Err(MaaError::new(
                            MaaCode::InvalidParams,
                            "unsupported_capability: FightStart task max_runs must be 1 per run",
                        )
                        .context(json!({"reason_code": "unsupported_capability"})));
                    }
                }
                for key in ["plan_id", "plan_hash", "stage", "checkpoint_run_id"] {
                    if let Some(v) = obj.get(key) {
                        if !v.as_str().is_some_and(|s| !s.trim().is_empty()) {
                            return Err(MaaError::new(
                                MaaCode::InvalidParams,
                                format!("FightStart `{key}` must be a non-empty string"),
                            )
                            .context(json!({"reason_code": "invalid_params"})));
                        }
                    }
                }
                for key in ["sanity_cost", "sanity_floor"] {
                    if let Some(v) = obj.get(key) {
                        if !v.as_u64().is_some_and(|n| n <= u32::MAX as u64) {
                            return Err(MaaError::new(
                                MaaCode::InvalidParams,
                                format!("FightStart `{key}` must be a non-negative integer"),
                            )
                            .context(json!({"reason_code": "invalid_params"})));
                        }
                    }
                }
                return Ok(());
            }
            "SanityInspect" => {
                for key in obj.keys() {
                    if !matches!(key.as_str(), "plan_id" | "plan_hash") {
                        return Err(MaaError::new(
                            MaaCode::InvalidParams,
                            format!(
                                "unsupported_capability: SanityInspect accepts only optional plan_id/plan_hash; rejected `{key}`"
                            ),
                        )
                        .context(json!({"reason_code": "unsupported_capability"})));
                    }
                    if !obj
                        .get(key)
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty())
                    {
                        return Err(MaaError::new(
                            MaaCode::InvalidParams,
                            format!("SanityInspect `{key}` must be a non-empty string"),
                        )
                        .context(json!({"reason_code": "invalid_params"})));
                    }
                }
                return Ok(());
            }
            "Award" | "MailInspect" | "MailClaim" | "FightInspect" | "RecruitInspect"
            | "RecruitStart" | "MallInspect" | "MallBuyCredit" | "InfrastInspect"
            | "InfrastCollect" | "AwardInspect" => {
                if !obj.is_empty() {
                    return Err(MaaError::new(
                        MaaCode::InvalidParams,
                        format!(
                            "unsupported_capability: {task_type} M2 slice accepts only an empty params object {{}}"
                        ),
                    )
                    .context(json!({
                        "reason_code": "unsupported_capability",
                        "task_type": task_type,
                        "supported_params": {},
                    })));
                }
                return Ok(());
            }
            "GenericFight" | "InfrastShift" | "DailyRun" | "RecruitAuto" | "MallAuto"
            | "Annihilation" => {
                return pc_tasks::validate_pc_task_params(task_type, obj);
            }
            "StartUp" => {}
            "Mission" => {
                return Err(MaaError::new(
                    MaaCode::InvalidParams,
                    "unsupported_capability: task type `Mission` does not exist in tasks.json; use `Award` (AwardBegin/Award) in the M2 slice",
                )
                .context(json!({
                    "reason_code": "unsupported_capability",
                    "task_type": "Mission",
                    "alias_of": "Award",
                })));
            }
            _ => {
                return Err(MaaError::new(
                    MaaCode::InvalidParams,
                    format!("unsupported_capability: task type `{task_type}` is not supported in the M2 slice (StartUp, Award, MailInspect, MailClaim, FightInspect, FightStart, RecruitInspect, RecruitStart, RecruitAuto, MallInspect, MallBuyCredit, MallAuto, Annihilation, InfrastInspect, InfrastCollect, SanityInspect, AwardInspect, GenericFight, InfrastShift, DailyRun)"),
                )
                .context(json!({"reason_code": "unsupported_capability", "task_type": task_type})));
            }
        }
        if obj.get("start_game_enabled") != Some(&Value::Bool(false)) {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                "unsupported_capability: start_game_enabled=true is rejected in M1-A (cold start is outside StartUp closure); pass start_game_enabled=false and keep the client at 开始唤醒",
            )
            .context(json!({
                "reason_code": "unsupported_capability",
                "capability": "start_game_enabled",
                "hint": "set start_game_enabled=false",
            })));
        }
        if let Some(name) = obj.get("account_name").and_then(|v| v.as_str()) {
            if !name.trim().is_empty() {
                return Err(MaaError::new(
                    MaaCode::InvalidParams,
                    "unsupported_capability: account_name/account switching is outside the M1-A StartUp closure",
                )
                .context(json!({
                    "reason_code": "unsupported_capability",
                    "capability": "account_switch",
                })));
            }
        }
        if obj.get("account_switch").and_then(|v| v.as_bool()) == Some(true) {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                "unsupported_capability: account switching is outside the M1-A StartUp closure",
            )
            .context(json!({
                "reason_code": "unsupported_capability",
                "capability": "account_switch",
            })));
        }
        Ok(())
    }
}
