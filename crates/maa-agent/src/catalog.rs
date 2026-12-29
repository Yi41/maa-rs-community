//! What the agent knows about each supported task: risk, spending, prerequisites, the state it
//! produces, and conservative action/time estimates. `consuming`/`irreversible` must agree with
//! `maa_types::task::TASK_POLICY_METADATA` (enforced by a test), so the agent can never
//! understate a risk the daemon already knows about.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    /// Reads the screen; navigation taps only, nothing spent.
    ReadOnly,
    /// Writes but spends nothing (claiming rewards).
    LowWrite,
    /// Spends a resource or cannot be undone: needs explicit human approval.
    HighRisk,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Spend {
    /// Resource kind as used in `Constraints::forbid` (`sanity`, `credit`, `recruit_permit` …).
    pub resource: &'static str,
    /// Expected amount per run (measured on the supported slice).
    pub amount: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskSpec {
    pub task_type: &'static str,
    pub capability: &'static str,
    pub risk: Risk,
    pub consuming: bool,
    pub irreversible: bool,
    /// The daemon's default policy for this capability is Ask: a human grant is required even
    /// when nothing is spent (e.g. `mail:claim`).
    pub default_ask: bool,
    /// Run `reason` values that mean this task did what it is for. Empty: any completed run.
    pub success_reasons: &'static [&'static str],
    pub spends: &'static [Spend],
    /// State facts that must be known (not Unknown/Stale) before this task may be planned.
    pub requires_facts: &'static [&'static str],
    /// State facts this task refreshes (read by the projector afterwards).
    pub produces_facts: &'static [&'static str],
    /// Conservative upper bounds used for plan budgets.
    pub max_actions: u32,
    pub max_seconds: u32,
    pub scope_note: &'static str,
}

pub const CATALOG: &[TaskSpec] = &[
    TaskSpec {
        task_type: "StartUp",
        capability: "task:start",
        risk: Risk::LowWrite,
        consuming: false,
        irreversible: false,
        default_ask: false,
        success_reasons: &[],
        spends: &[],
        requires_facts: &[],
        produces_facts: &[],
        max_actions: 120,
        max_seconds: 600,
        scope_note: "reach the lobby; cold start and account switching are unsupported",
    },
    TaskSpec {
        task_type: "Award",
        capability: "task:start",
        risk: Risk::LowWrite,
        consuming: false,
        irreversible: false,
        default_ask: false,
        success_reasons: &[],
        spends: &[],
        requires_facts: &[],
        produces_facts: &[],
        max_actions: 60,
        max_seconds: 300,
        scope_note: "default reward claim path, empty params",
    },
    TaskSpec {
        task_type: "MailInspect",
        capability: "mail:inspect",
        risk: Risk::ReadOnly,
        consuming: false,
        irreversible: false,
        default_ask: false,
        success_reasons: &[],
        spends: &[],
        requires_facts: &[],
        produces_facts: &["mail.claimable"],
        max_actions: 10,
        max_seconds: 120,
        scope_note: "lobby red-dot check; exits early when no mail",
    },
    TaskSpec {
        task_type: "MailClaim",
        capability: "mail:claim",
        risk: Risk::LowWrite,
        consuming: false,
        irreversible: false,
        default_ask: true,
        success_reasons: &[],
        spends: &[],
        requires_facts: &["mail.claimable"],
        produces_facts: &["mail.claimable"],
        max_actions: 20,
        max_seconds: 180,
        scope_note: "single claim; red-dot path not yet verified on a real device (policy: Ask)",
    },
    TaskSpec {
        task_type: "FightInspect",
        capability: "fight:inspect",
        risk: Risk::ReadOnly,
        consuming: false,
        irreversible: false,
        default_ask: false,
        success_reasons: &["fight_ready"],
        spends: &[],
        requires_facts: &[],
        produces_facts: &["fight.ready"],
        max_actions: 5,
        max_seconds: 60,
        scope_note: "confirms the stage detail page; does NOT read sanity",
    },
    TaskSpec {
        task_type: "FightStart",
        capability: "fight:start",
        risk: Risk::HighRisk,
        consuming: true,
        irreversible: true,
        default_ask: true,
        success_reasons: &["fight_completed"],
        spends: &[Spend {
            resource: "sanity",
            amount: 6,
        }],
        requires_facts: &["sanity.current"],
        // `FightSanityGuard.currentSanity` is a pre-battle read, not a post-battle sanity
        // observation. Only the read-only `SanityInspect` may produce `sanity.current`.
        produces_facts: &[],
        max_actions: 40,
        max_seconds: 600,
        scope_note: "fixed stage 1-7, one battle per run, daemon caps stage cost at 30",
    },
    TaskSpec {
        task_type: "RecruitInspect",
        capability: "recruit:inspect",
        risk: Risk::ReadOnly,
        consuming: false,
        irreversible: false,
        default_ask: false,
        success_reasons: &["recruit_inspected"],
        spends: &[],
        requires_facts: &[],
        produces_facts: &["recruit.tags", "recruit.manual_review_required"],
        max_actions: 5,
        max_seconds: 60,
        scope_note: "reads the current slot's tags on the tag page",
    },
    TaskSpec {
        task_type: "RecruitStart",
        capability: "recruit:start",
        risk: Risk::HighRisk,
        consuming: true,
        irreversible: true,
        default_ask: true,
        success_reasons: &["recruit_started"],
        spends: &[Spend {
            resource: "recruit_permit",
            amount: 1,
        }],
        requires_facts: &["recruit.manual_review_required"],
        produces_facts: &[],
        max_actions: 10,
        max_seconds: 120,
        scope_note: "one slot, ordinary tags only; rare/senior/top tags fail closed",
    },
    TaskSpec {
        task_type: "MallInspect",
        capability: "mall:inspect",
        risk: Risk::ReadOnly,
        consuming: false,
        irreversible: false,
        default_ask: false,
        success_reasons: &["mall_inspected"],
        spends: &[],
        requires_facts: &[],
        produces_facts: &["credit.balance", "mall.purchasable"],
        max_actions: 10,
        max_seconds: 120,
        scope_note: "credit store overview, read-only",
    },
    TaskSpec {
        task_type: "MallBuyCredit",
        capability: "mall:buy_credit",
        risk: Risk::HighRisk,
        consuming: true,
        irreversible: true,
        default_ask: true,
        success_reasons: &["mall_purchased"],
        // Price varies per item; 50 is the measured ordinary-material price, used as estimate.
        spends: &[Spend {
            resource: "credit",
            amount: 50,
        }],
        requires_facts: &["credit.balance", "mall.purchasable"],
        produces_facts: &["credit.balance", "mall.purchasable"],
        max_actions: 10,
        max_seconds: 120,
        scope_note: "one ordinary item per run with credit only",
    },
    TaskSpec {
        task_type: "InfrastInspect",
        capability: "infrast:inspect",
        risk: Risk::ReadOnly,
        consuming: false,
        irreversible: false,
        default_ask: false,
        success_reasons: &["infrast_inspected"],
        spends: &[],
        requires_facts: &[],
        produces_facts: &["infrast.rooms", "infrast.notification_visible"],
        max_actions: 5,
        max_seconds: 120,
        scope_note: "base overview room detection; no shifts",
    },
    TaskSpec {
        task_type: "InfrastCollect",
        capability: "infrast:collect",
        risk: Risk::LowWrite,
        consuming: false,
        irreversible: false,
        default_ask: true,
        success_reasons: &["infrast_collected", "infrast_nothing_to_collect"],
        spends: &[],
        requires_facts: &[],
        produces_facts: &[],
        max_actions: 10,
        max_seconds: 180,
        scope_note: "collect only confirmed base notification/reward; no shifts, drones, delete or unknown red dots",
    },
    TaskSpec {
        task_type: "SanityInspect",
        capability: "sanity:inspect",
        risk: Risk::ReadOnly,
        consuming: false,
        irreversible: false,
        default_ask: false,
        success_reasons: &["sanity_inspected"],
        spends: &[],
        requires_facts: &[],
        produces_facts: &["sanity.current", "sanity.max"],
        max_actions: 0,
        max_seconds: 60,
        scope_note: "zero clicks; reads sanity on an already-open 1-7 detail page or lobby; fails on any other surface",
    },
    TaskSpec {
        task_type: "AwardInspect",
        capability: "award:inspect",
        risk: Risk::ReadOnly,
        consuming: false,
        irreversible: false,
        default_ask: false,
        success_reasons: &["award_inspected"],
        spends: &[],
        requires_facts: &[],
        produces_facts: &["award.claimable", "award.section"],
        max_actions: 0,
        max_seconds: 60,
        scope_note: "zero clicks; reads the open tab of an already-open mission page, never claims",
    },
    TaskSpec {
        task_type: "GenericFight",
        capability: "fight:start",
        risk: Risk::HighRisk,
        consuming: true,
        irreversible: true,
        default_ask: true,
        success_reasons: &["generic_fight_completed"],
        spends: &[Spend {
            resource: "sanity",
            amount: 6,
        }],
        requires_facts: &[],
        produces_facts: &[],
        max_actions: 100,
        max_seconds: 1800,
        scope_note: "multi-resolution generic battle driver with explicit sanity/run budgets; requires human approval",
    },
    TaskSpec {
        task_type: "InfrastShift",
        capability: "infrast:collect",
        risk: Risk::LowWrite,
        consuming: false,
        irreversible: false,
        default_ask: true,
        success_reasons: &["infrast_shift_completed"],
        spends: &[],
        requires_facts: &[],
        produces_facts: &[],
        max_actions: 120,
        max_seconds: 600,
        scope_note: "multi-resolution RIIC operator shift driver; stops on popups or black frames",
    },
    TaskSpec {
        task_type: "DailyRun",
        capability: "task:consuming",
        risk: Risk::HighRisk,
        consuming: true,
        irreversible: true,
        default_ask: true,
        success_reasons: &["daily_completed"],
        spends: &[Spend {
            resource: "sanity",
            amount: 6,
        }],
        requires_facts: &[],
        produces_facts: &[],
        max_actions: 300,
        max_seconds: 3600,
        scope_note: "persisted checkpoint daily orchestrator; fail-closed on redlines and ambiguous consuming steps",
    },
    TaskSpec {
        task_type: "RecruitAuto",
        capability: "recruit:start",
        risk: Risk::HighRisk,
        consuming: true,
        irreversible: true,
        default_ask: true,
        success_reasons: &["recruit_auto_completed"],
        spends: &[Spend {
            resource: "permit",
            amount: 1,
        }],
        requires_facts: &[],
        produces_facts: &[],
        max_actions: 80,
        max_seconds: 600,
        scope_note: "multi-slot collector and 09h00m ordinary-tag dispatcher; skips rare/senior tags",
    },
    TaskSpec {
        task_type: "MallAuto",
        capability: "mall:buy_credit",
        risk: Risk::HighRisk,
        consuming: true,
        irreversible: true,
        default_ask: true,
        success_reasons: &["mall_auto_completed"],
        spends: &[Spend {
            resource: "credit",
            amount: 200,
        }],
        requires_facts: &[],
        produces_facts: &[],
        max_actions: 80,
        max_seconds: 600,
        scope_note: "human-only credit claim + multi-item whitelisted ordinary materials (<=200/500)",
    },
    TaskSpec {
        task_type: "Annihilation",
        capability: "fight:start",
        risk: Risk::HighRisk,
        consuming: true,
        irreversible: true,
        default_ask: true,
        success_reasons: &[
            "annihilation_max_runs_reached",
            "annihilation_weekly_cap_reached",
            "annihilation_no_proxy_card_skipped",
            "insufficient_sanity",
        ],
        spends: &[Spend {
            resource: "sanity",
            amount: 25,
        }],
        requires_facts: &[],
        produces_facts: &[],
        max_actions: 100,
        max_seconds: 3600,
        scope_note: "weekly annihilation proxy-card runner; skips full battle unless opted in",
    },
];

pub fn spec(task_type: &str) -> Option<&'static TaskSpec> {
    CATALOG.iter().find(|t| t.task_type == task_type)
}

/// Facts that a run of this task makes out of date, whatever its outcome: readings taken before
/// it no longer describe the account.
pub fn outdates(task_type: &str) -> &'static [&'static str] {
    match task_type {
        "Award" => &["award.claimable", "award.section"],
        "MailClaim" => &["mail.claimable"],
        "RecruitStart" | "RecruitAuto" => &["recruit.tags", "recruit.manual_review_required"],
        "MallBuyCredit" | "MallAuto" => &["credit.balance", "mall.purchasable"],
        "InfrastCollect" => &["infrast.notification_visible"],
        "InfrastShift" => &["infrast.rooms", "infrast.notification_visible"],
        "DailyRun" => &[
            "sanity.current",
            "credit.balance",
            "mall.purchasable",
            "recruit.tags",
            "recruit.manual_review_required",
            "infrast.rooms",
            "infrast.notification_visible",
            "award.claimable",
            "award.section",
            "mail.claimable",
            "fight.ready",
        ],
        _ if spends_sanity(task_type) => &["sanity.current"],
        _ => &[],
    }
}

/// Whether a run of this task may lower the account's sanity.
pub fn spends_sanity(task_type: &str) -> bool {
    spec(task_type).is_some_and(|t| t.spends.iter().any(|s| s.resource == "sanity"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outdates_covers_all_state_mutating_write_tasks() {
        assert_eq!(
            outdates("MallBuyCredit"),
            &["credit.balance", "mall.purchasable"]
        );
        assert_eq!(outdates("Award"), &["award.claimable", "award.section"]);
        assert_eq!(outdates("MailClaim"), &["mail.claimable"]);
        assert_eq!(
            outdates("RecruitStart"),
            &["recruit.tags", "recruit.manual_review_required"]
        );
        assert_eq!(
            outdates("InfrastCollect"),
            &["infrast.notification_visible"]
        );
        assert_eq!(
            outdates("InfrastShift"),
            &["infrast.rooms", "infrast.notification_visible"]
        );
        assert_eq!(outdates("FightStart"), &["sanity.current"]);
        assert_eq!(outdates("GenericFight"), &["sanity.current"]);
        assert!(outdates("DailyRun").contains(&"sanity.current"));
        assert!(outdates("DailyRun").contains(&"mail.claimable"));
        assert!(outdates("DailyRun").contains(&"credit.balance"));
        assert!(outdates("SanityInspect").is_empty());
        assert!(outdates("MailInspect").is_empty());
    }
}
