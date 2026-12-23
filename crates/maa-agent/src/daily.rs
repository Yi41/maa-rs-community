//! M6 daily orchestration helpers: objective labels and per-capability grant drafts.
//!
//! These are presentation/audit helpers only. They never grant anything, never broaden a
//! capability, and never merge capabilities into a wildcard permission: every draft is one
//! concrete capability with its own scope, TTL, resource limit and plan hash.

use std::collections::BTreeMap;

use maa_types::policy::GrantRequest;
use serde::Serialize;

use crate::catalog::{spec, Risk};
use crate::plan::Plan;
use crate::validate::Verdict;

#[derive(Debug, Clone, Serialize)]
pub struct GrantDraft {
    pub capability: String,
    pub steps: Vec<String>,
    pub risk: Risk,
    pub ttl_seconds: Option<u64>,
    /// Upper-bound resource spend declared by this capability's planned steps.
    pub resource_limits: BTreeMap<String, u32>,
    /// True when a human must explicitly approve N runs for a multi-run FightStart grant.
    pub multi_run_confirmation_required: bool,
    pub grant_request: GrantRequest,
    /// Human-reviewable command; the agent itself never executes policy.grant.
    pub cli: String,
}

/// Ordered, deduplicated objective labels derived from the plan's concrete steps.
pub fn objective_labels(plan: &Plan) -> Vec<String> {
    let mut out = Vec::new();
    for s in &plan.steps {
        let label = match s.task_type.as_str() {
            "StartUp" => "ensure_lobby",
            "Award" => "claim_task_rewards",
            "MailInspect" | "MailClaim" => "claim_mail",
            "RecruitInspect" | "RecruitStart" => "check_recruit",
            "InfrastInspect" => "inspect_infrast",
            "InfrastCollect" => "collect_infrast",
            "MallInspect" | "MallBuyCredit" => "check_credit_store",
            "FightStart" | "SanityInspect" => "spend_sanity",
            "AwardInspect" => "check_task_rewards",
            other => other,
        };
        if !out.iter().any(|x| x == label) {
            out.push(label.to_string());
        }
    }
    out
}

/// Build independent grant drafts from validator approval groups (one per capability).
pub fn grant_drafts(plan: &Plan, verdict: &Verdict) -> Vec<GrantDraft> {
    verdict
        .approvals
        .iter()
        .map(|a| {
            let mut risk = Risk::ReadOnly;
            let mut limits = BTreeMap::new();
            for step in plan.steps.iter().filter(|s| a.steps.contains(&s.id)) {
                if let Some(c) = spec(&step.task_type) {
                    risk = risk.max(c.risk);
                }
                for (resource, amount) in &step.spends {
                    *limits.entry(resource.clone()).or_insert(0) += *amount;
                }
            }
            let count = a.grant_request.budget.count.unwrap_or(1);
            let mut grant_request = a.grant_request.clone();
            // Every capability's draft is explicitly bound to this plan hash. Multi-run fight
            // grants already carry it; single-run drafts also record it for audit and cannot be
            // borrowed by another plan.
            grant_request.plan_id = Some(plan.plan_hash.clone());
            let cli = format!(
                "maa policy grant '{}'",
                serde_json::to_string(&grant_request).unwrap_or_default()
            );
            GrantDraft {
                capability: a.capability.clone(),
                steps: a.steps.clone(),
                risk,
                ttl_seconds: a.grant_request.ttl_seconds,
                resource_limits: limits,
                multi_run_confirmation_required: a.capability == "fight:start" && count > 1,
                grant_request,
                cli,
            }
        })
        .collect()
}
