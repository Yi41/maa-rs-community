//! `GoalSpec`: the structured contract between a language model and the agent.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const GOAL_SCHEMA_ID: &str = "maa-rs/agent-goal/1";

/// What the user wants, expressed as outcomes plus limits. No coordinates, no node names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalSpec {
    /// Must be `maa-rs/agent-goal/1`.
    pub schema: String,
    /// Free text kept only for the report; never interpreted by the planner.
    #[serde(default)]
    pub note: String,
    pub objectives: Vec<Objective>,
    #[serde(default)]
    pub constraints: Constraints,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Objective {
    /// Make sure the game is at the lobby (StartUp).
    EnsureLobby,
    /// Only look whether the open mission tab has rewards to collect (AwardInspect). Nothing is
    /// claimed, and the answer never adds a claiming step. The mission page must already be open.
    CheckTaskRewards,
    /// Claim daily/weekly task rewards (Award).
    ClaimTaskRewards,
    /// Claim mail rewards if any are present (MailInspect, then MailClaim).
    ClaimMail,
    /// Look at the credit store; optionally buy up to `max_purchases` ordinary items with credit.
    CheckCreditStore {
        #[serde(default)]
        max_purchases: u32,
    },
    /// Read the base overview (read-only; no shifts).
    InspectInfrast,
    /// Inspect the base overview and collect only confirmed, safe rewards (no shifts/drones).
    CollectInfrast,
    /// Read current recruitment tags; optionally start one recruitment with ordinary tags.
    CheckRecruit {
        #[serde(default)]
        start_one: bool,
    },
    /// Spend sanity on the only supported stage (fixed 1-7), at most `max_runs` times (1..=5).
    /// Every run is planned with a fresh SanityInspect checkpoint and requires an explicit
    /// daemon/agent `--allow-ai-multi-run` opt-in plus a human-signed multi-run grant.
    SpendSanity { max_runs: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Constraints {
    /// Never let sanity drop below this value.
    pub sanity_floor: u32,
    /// Resource kinds that must never be spent, e.g. `originium`, `sanity_potion`, `paid`,
    /// `recruit_permit`, `credit`. Anything listed here blocks every step that spends it.
    pub forbid: Vec<String>,
    /// Upper bound on dispatched device actions across the whole plan.
    pub max_actions: u32,
    /// Upper bound on wall-clock time for the whole plan.
    pub max_minutes: u32,
    /// Unknown screens or unknown state always pause; this cannot be turned off.
    pub pause_on_unknown: bool,
}

impl Default for Constraints {
    fn default() -> Self {
        Self {
            sanity_floor: 0,
            forbid: vec!["originium".into(), "sanity_potion".into(), "paid".into()],
            max_actions: 400,
            max_minutes: 60,
            pause_on_unknown: true,
        }
    }
}

/// Resource kinds that are always forbidden regardless of what the goal says (hard redlines).
pub const ALWAYS_FORBIDDEN: &[&str] = &["originium", "sanity_potion", "paid", "orundum", "gacha"];

/// Largest `max_purchases` a goal may ask for; keeps plans (and planning time) bounded.
pub const MAX_PURCHASES: u32 = 50;
/// Largest `spend_sanity.max_runs` a goal may ask for (fixed 1-7, 6 sanity/run, floor check each run).
pub const MAX_SANITY_RUNS: u32 = 5;

impl GoalSpec {
    pub fn parse(json: &str) -> Result<Self, String> {
        let g: GoalSpec = serde_json::from_str(json).map_err(|e| format!("invalid goal: {e}"))?;
        // Serde's `deny_unknown_fields` on internally tagged enums enforces struct variants,
        // while unit variants ignore extra keys; reject any extra keys on unit objectives too.
        if let Ok(raw) = serde_json::from_str::<serde_json::Value>(json) {
            if let Some(objs) = raw.get("objectives").and_then(|v| v.as_array()) {
                for (obj, raw_obj) in g.objectives.iter().zip(objs.iter()) {
                    let is_unit = matches!(
                        obj,
                        Objective::EnsureLobby
                            | Objective::CheckTaskRewards
                            | Objective::ClaimTaskRewards
                            | Objective::ClaimMail
                            | Objective::InspectInfrast
                            | Objective::CollectInfrast
                    );
                    if is_unit {
                        if let Some(map) = raw_obj.as_object() {
                            if let Some(extra) = map.keys().find(|k| k.as_str() != "kind") {
                                return Err(format!(
                                    "invalid goal: unknown field `{extra}` on objective"
                                ));
                            }
                        }
                    }
                }
            }
        }
        if g.schema != GOAL_SCHEMA_ID {
            return Err(format!("goal.schema must be `{GOAL_SCHEMA_ID}`"));
        }
        if g.objectives.is_empty() {
            return Err("goal has no objectives".into());
        }
        let too_many = g.objectives.iter().any(|o| {
            matches!(o, Objective::CheckCreditStore { max_purchases } if *max_purchases > MAX_PURCHASES)
        });
        if too_many {
            return Err(format!("max_purchases must be at most {MAX_PURCHASES}"));
        }
        for o in &g.objectives {
            if let Objective::SpendSanity { max_runs } = o {
                if !(1..=MAX_SANITY_RUNS).contains(max_runs) {
                    return Err(format!(
                        "spend_sanity.max_runs must be within 1..={MAX_SANITY_RUNS}"
                    ));
                }
            }
        }
        Ok(g)
    }

    /// Effective prohibitions: the goal's list plus the hard redlines, sorted and deduplicated.
    pub fn forbidden(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .constraints
            .forbid
            .iter()
            .map(|s| s.to_ascii_lowercase())
            .chain(ALWAYS_FORBIDDEN.iter().map(|s| s.to_string()))
            .collect();
        v.sort();
        v.dedup();
        v
    }

    pub fn json_schema() -> serde_json::Value {
        serde_json::to_value(schemars::schema_for!(GoalSpec)).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objective_rejects_unknown_fields() {
        let bad_struct = r#"{
            "schema": "maa-rs/agent-goal/1",
            "objectives": [{"kind": "spend_sanity", "max_runs": 1, "stage": "1-7"}]
        }"#;
        assert!(GoalSpec::parse(bad_struct).is_err());

        let bad_unit = r#"{
            "schema": "maa-rs/agent-goal/1",
            "objectives": [{"kind": "ensure_lobby", "extra_flag": true}]
        }"#;
        assert!(GoalSpec::parse(bad_unit).is_err());
    }
}
