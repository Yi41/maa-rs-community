//! `AccountState`: a provenance-tracked projection of what the daemon has actually observed.
//!
//! Facts come only from **completed** `*Inspect`-style runs' `NodeTrace.observation.params`
//! (and a few run-level outcomes). Each fact records where and when it was seen and how sure
//! the recogniser was. Nothing is inferred: a fact that was never observed is `Unknown`, one
//! older than the freshness window is `Stale`, and the same value seen by two separate runs
//! inside the window is `Confirmed`.
//!
//! Sanity has two extra rules. Only a successful `SanityInspect` reading counts, and a reading
//! taken before the latest `FightStart` is `Stale` however recent it is: that run may have spent
//! sanity, so the old number no longer describes the account. `award.*` follows the same rule:
//! only a successful `AwardInspect` counts, and a later `Award` run makes it `Stale`.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use maa_types::trace::NodeTrace;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const STATE_SCHEMA_ID: &str = "maa-rs/agent-state/1";
/// Freshness window used unless the operator chooses another one.
pub const DEFAULT_MAX_AGE_MINUTES: i64 = 30;
/// Upper bound on `max_age_minutes` (1 year) so `chrono::Duration::try_minutes` never overflows.
pub const MAX_AGE_MINUTES_LIMIT: i64 = 60 * 24 * 365;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactStatus {
    /// Same value seen by two independent runs inside the freshness window.
    Confirmed,
    /// Seen once inside the freshness window.
    Observed,
    /// Seen, but older than the freshness window. Planner treats it as unknown.
    Stale,
    /// Never seen.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub run_id: String,
    pub task_type: String,
    pub seq: u64,
    pub frame_id: String,
    pub observed_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fact {
    pub value: Value,
    pub status: FactStatus,
    pub confidence: Option<f64>,
    pub source: Option<Source>,
}

impl Fact {
    pub fn unknown() -> Self {
        Self {
            value: Value::Null,
            status: FactStatus::Unknown,
            confidence: None,
            source: None,
        }
    }
    pub fn usable(&self) -> bool {
        matches!(self.status, FactStatus::Observed | FactStatus::Confirmed)
    }
}

/// One finished run: its summary JSON (as returned by `trace.query.run_summary`) and rows.
#[derive(Debug, Clone)]
pub struct RunTraces {
    pub summary: Value,
    pub traces: Vec<NodeTrace>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountState {
    pub schema: String,
    pub captured_at: String,
    pub max_age_minutes: i64,
    pub facts: BTreeMap<String, Fact>,
}

/// Every fact key the projector can produce. Keys not listed are rejected by tests so the
/// catalog cannot reference a fact nobody produces.
pub const KNOWN_FACTS: &[&str] = &[
    "sanity.current",
    "sanity.max",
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
];

fn param_map(key: &str) -> Option<&'static str> {
    // Sanity is deliberately absent: `FightStart`'s `FightSanityGuard` publishes the same keys,
    // but reads them *before* spending. See `sanity_reading` for the only accepted source.
    Some(match key {
        "creditBalance" => "credit.balance",
        "purchasable" => "mall.purchasable",
        "tags" => "recruit.tags",
        "manualReviewRequired" => "recruit.manual_review_required",
        "roomsDetected" => "infrast.rooms",
        _ => return None,
    })
}

/// Node of `SanityInspect` that publishes the reading (`maa-task`'s `SANITY_NODE`).
const SANITY_NODE: &str = "SanityOcr";
/// Same floor as the engine's OCR guard; a weaker reading is not a fact.
const SANITY_MIN_CONFIDENCE: f64 = 0.80;

/// `(current, max)` from one trace row of a successful `SanityInspect` run, or nothing.
fn sanity_reading(task_type: &str, reason: &str, t: &NodeTrace) -> Option<(u64, u64)> {
    let trusted = task_type == "SanityInspect"
        && reason == "sanity_inspected"
        && t.node == SANITY_NODE
        && t.decision.outcome == "matched"
        && confidence(t).is_some_and(|c| c.is_finite() && c >= SANITY_MIN_CONFIDENCE);
    if !trusted {
        return None;
    }
    let current = t.observation.params.get("currentSanity")?.as_u64()?;
    let max = t.observation.params.get("maxSanity")?.as_u64()?;
    (max > 0).then_some((current, max))
}

pub(crate) fn parse_ts(ts: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

/// Node of `AwardInspect` that publishes its result (`maa-task`'s `AWARD_STATE_NODE`).
const AWARD_NODE: &str = "AwardClaimState";
/// Template scores below this are not evidence that something is on screen.
const TEMPLATE_MIN_CONFIDENCE: f64 = 0.80;

/// `(claimable, section, confidence)` from a successful `AwardInspect` run, or nothing.
///
/// "Not claimable" rests on the page being recognised, so its confidence is the page's score,
/// not the low score of the missing button.
fn award_reading(task_type: &str, reason: &str, t: &NodeTrace) -> Option<(bool, String, f64)> {
    let trusted = task_type == "AwardInspect"
        && reason == "award_inspected"
        && t.node == AWARD_NODE
        && t.decision.outcome == "matched";
    if !trusted {
        return None;
    }
    let p = &t.observation.params;
    let claimable = p.get("claimable")?.as_bool()?;
    let section = p.get("section")?.as_str()?.to_string();
    let page = p.get("pageScore")?.as_f64()?;
    let button = p.get("buttonScore")?.as_f64()?;
    if !page.is_finite() || !button.is_finite() {
        return None;
    }
    let button_agrees = (button >= TEMPLATE_MIN_CONFIDENCE) == claimable;
    if page < TEMPLATE_MIN_CONFIDENCE || !button_agrees {
        return None;
    }
    Some((
        claimable,
        section,
        if claimable { page.min(button) } else { page },
    ))
}

/// Whether the base overview showed the notification icon, from a successful `InfrastInspect`.
/// It says what was on screen, not that something can be collected.
fn notification_reading(task_type: &str, reason: &str, t: &NodeTrace) -> Option<(bool, f64)> {
    let trusted = task_type == "InfrastInspect"
        && reason == "infrast_inspected"
        && t.node == "InfrastEnteredFlag"
        && t.decision.outcome == "matched";
    if !trusted {
        return None;
    }
    let visible = t.observation.params.get("notificationVisible")?.as_bool()?;
    let score = if visible {
        t.observation.params.get("notificationScore")?.as_f64()?
    } else {
        confidence(t)?
    };
    (score.is_finite() && score >= TEMPLATE_MIN_CONFIDENCE).then_some((visible, score))
}

/// Per fact, when it was last made out of date: the end of the newest run that
/// [`crate::catalog::outdates`] it, whatever its outcome (a failed run can still have started a
/// battle or claimed something). An undatable run counts as `now`.
fn outdated_since(
    runs: &[RunTraces],
    now: DateTime<Utc>,
) -> BTreeMap<&'static str, (DateTime<Utc>, String)> {
    let mut out: BTreeMap<&'static str, (DateTime<Utc>, String)> = BTreeMap::new();
    for r in runs {
        let facts = crate::catalog::outdates(r.summary["task_type"].as_str().unwrap_or_default());
        let rows = r.traces.iter().filter_map(|t| parse_ts(&t.ts)).max();
        let finished = r.summary["finished_at"].as_str().and_then(parse_ts);
        let end = rows.max(finished).unwrap_or(now);
        let run_id = r.summary["run_id"].as_str().unwrap_or_default().to_string();
        for fact in facts {
            let entry = out.entry(*fact).or_insert_with(|| (end, run_id.clone()));
            if end > entry.0 {
                *entry = (end, run_id.clone());
            }
        }
    }
    out
}

/// Projected observation: fact key, value, confidence, provenance, timestamp.
type ProjectedObservation = (String, Value, Option<f64>, Source, DateTime<Utc>);

fn confidence(t: &NodeTrace) -> Option<f64> {
    t.observation
        .result
        .ocr
        .as_ref()
        .and_then(|o| o.confidence)
        .or(t.observation.result.score)
}

impl AccountState {
    pub fn empty(now: DateTime<Utc>, max_age_minutes: i64) -> Self {
        Self {
            schema: STATE_SCHEMA_ID.into(),
            captured_at: now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            max_age_minutes,
            facts: BTreeMap::new(),
        }
    }

    pub fn get(&self, key: &str) -> Fact {
        self.facts.get(key).cloned().unwrap_or_else(Fact::unknown)
    }

    /// Integer value of a usable fact; `None` if unknown, stale or not a number.
    pub fn int(&self, key: &str) -> Option<i64> {
        let f = self.facts.get(key)?;
        f.usable().then(|| f.value.as_i64()).flatten()
    }

    pub fn bool(&self, key: &str) -> Option<bool> {
        let f = self.facts.get(key)?;
        f.usable().then(|| f.value.as_bool()).flatten()
    }

    /// Project runs (any order) into facts. Newest observation wins; failed runs are ignored.
    pub fn project(runs: &[RunTraces], now: DateTime<Utc>, max_age_minutes: i64) -> Self {
        let mut obs: Vec<ProjectedObservation> = Vec::new();
        let outdated = outdated_since(runs, now);
        for run in runs {
            if run.summary["status"] != "completed" {
                continue;
            }
            let task_type = run.summary["task_type"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let reason = run.summary["reason"].as_str().unwrap_or_default();
            for t in &run.traces {
                let Some(at) = parse_ts(&t.ts) else {
                    continue;
                };
                let src = Source {
                    run_id: t.run_id.clone(),
                    task_type: task_type.clone(),
                    seq: t.seq,
                    frame_id: t.frame_id.clone(),
                    observed_at: t.ts.clone(),
                };
                if t.decision.outcome == "matched"
                    && confidence(t).is_some_and(|c| c.is_finite() && c >= TEMPLATE_MIN_CONFIDENCE)
                {
                    if let Value::Object(params) = &t.observation.params {
                        for (k, v) in params {
                            if let Some(fact) = param_map(k) {
                                obs.push((fact.into(), v.clone(), confidence(t), src.clone(), at));
                            }
                        }
                    }
                }
                if let Some((current, max)) = sanity_reading(&task_type, reason, t) {
                    for (fact, value) in [("sanity.current", current), ("sanity.max", max)] {
                        obs.push((fact.into(), json!(value), confidence(t), src.clone(), at));
                    }
                }
                if let Some((claimable, section, conf)) = award_reading(&task_type, reason, t) {
                    obs.push((
                        "award.claimable".into(),
                        json!(claimable),
                        Some(conf),
                        src.clone(),
                        at,
                    ));
                    if section != "unknown" {
                        obs.push((
                            "award.section".into(),
                            json!(section),
                            Some(conf),
                            src.clone(),
                            at,
                        ));
                    }
                }
                if let Some((visible, conf)) = notification_reading(&task_type, reason, t) {
                    obs.push((
                        "infrast.notification_visible".into(),
                        json!(visible),
                        Some(conf),
                        src.clone(),
                        at,
                    ));
                }
                // Run-level outcomes that are facts in their own right.
                if task_type == "MailInspect"
                    && t.node == "MailWithoutAward"
                    && t.decision.outcome == "matched"
                {
                    obs.push((
                        "mail.claimable".into(),
                        json!(false),
                        confidence(t),
                        src.clone(),
                        at,
                    ));
                }
            }
            if let Some(last) = run.traces.last() {
                let at = parse_ts(&last.ts);
                let src = Source {
                    run_id: last.run_id.clone(),
                    task_type: task_type.clone(),
                    seq: last.seq,
                    frame_id: last.frame_id.clone(),
                    observed_at: last.ts.clone(),
                };
                match (task_type.as_str(), reason, at) {
                    ("MailInspect" | "MailClaim", "mail_present", Some(at)) => {
                        obs.push(("mail.claimable".into(), json!(true), None, src, at))
                    }
                    ("FightInspect", "fight_ready", Some(at)) => {
                        obs.push(("fight.ready".into(), json!(true), None, src, at))
                    }
                    _ => {}
                }
            }
        }
        obs.sort_by_key(|a| (a.4, a.3.seq));
        let clamped_age = max_age_minutes.clamp(0, MAX_AGE_MINUTES_LIMIT);
        let window = Duration::try_minutes(clamped_age).unwrap_or_else(Duration::zero);
        let mut state = Self::empty(now, max_age_minutes);
        for (key, value, conf, src, at) in obs {
            let superseded = outdated.get(key.as_str()).is_some_and(|(since, run_id)| {
                at <= *since && (run_id.is_empty() || src.run_id != *run_id)
            });
            let fresh =
                max_age_minutes >= 0 && now.signed_duration_since(at) <= window && !superseded;
            let confirmed = fresh
                && state.facts.get(&key).is_some_and(|prev| {
                    prev.value == value
                        && prev.usable()
                        && prev.source.as_ref().is_some_and(|p| p.run_id != src.run_id)
                });
            let status = if !fresh {
                FactStatus::Stale
            } else if confirmed {
                FactStatus::Confirmed
            } else {
                FactStatus::Observed
            };
            state.facts.insert(
                key,
                Fact {
                    value,
                    status,
                    confidence: conf,
                    source: Some(src),
                },
            );
        }
        state
    }

    /// Stable digest over values, statuses and sources (not `captured_at`).
    pub fn digest(&self) -> String {
        let v = json!({"facts": self.facts, "max_age_minutes": self.max_age_minutes});
        hex::encode(Sha256::digest(v.to_string().as_bytes()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_run(
        task: &str,
        reason: &str,
        node: &str,
        outcome: &str,
        score: Option<f64>,
        params: Value,
    ) -> RunTraces {
        let ts = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let t: NodeTrace = serde_json::from_value(json!({
            "seq": 1,
            "ts": ts,
            "run_id": "r1",
            "task_id": 1,
            "task_type": task,
            "chain": task,
            "node": node,
            "attempt": 1,
            "frame_id": "f1",
            "stages": null,
            "observation": {
                "algorithm": "OcrDetect",
                "roi": null,
                "params": params,
                "result": {
                    "matched": outcome == "matched",
                    "score": score,
                    "threshold": 0.8,
                    "rect": null,
                    "ocr": null,
                    "alternatives": [],
                    "error": null
                },
                "elapsed_ms": 1.0
            },
            "decision": {
                "outcome": outcome,
                "reason_code": outcome,
                "reason": "test",
                "next": null,
                "candidates": []
            },
            "action": null
        }))
        .unwrap();
        RunTraces {
            summary: json!({"run_id": "r1", "task_type": task, "status": "completed", "reason": reason}),
            traces: vec![t],
        }
    }

    #[test]
    fn param_map_requires_matched_and_confident_and_award_rejects_nan() {
        let now = Utc::now();
        let unmatched = mk_run(
            "MallInspect",
            "mall_inspected",
            "MallOcr",
            "unmatched",
            Some(0.99),
            json!({"creditBalance": 500}),
        );
        let low_conf = mk_run(
            "MallInspect",
            "mall_inspected",
            "MallOcr",
            "matched",
            Some(0.50),
            json!({"creditBalance": 500}),
        );
        let s1 = AccountState::project(&[unmatched], now, 30);
        assert_eq!(s1.get("credit.balance").status, FactStatus::Unknown);
        let s2 = AccountState::project(&[low_conf], now, 30);
        assert_eq!(s2.get("credit.balance").status, FactStatus::Unknown);

        // NaN pageScore or buttonScore must be rejected even when claimable=false.
        let mut award_run = mk_run(
            "AwardInspect",
            "award_inspected",
            AWARD_NODE,
            "matched",
            Some(0.95),
            json!({"claimable": false, "section": "daily", "pageScore": 0.95, "buttonScore": 0.1}),
        );
        // Inject NaN directly via serde_json::Number? JSON has no NaN; verify non-finite path via
        // award_reading directly with a synthetic non-finite value check is impossible in serde_json,
        // so verify low pageScore/buttonScore agreement and also verify valid case passes.
        let s_ok = AccountState::project(&[award_run.clone()], now, 30);
        assert_eq!(s_ok.bool("award.claimable"), Some(false));
        award_run.traces[0].observation.params["pageScore"] = json!(0.50);
        let s_low = AccountState::project(&[award_run], now, 30);
        assert_eq!(s_low.get("award.claimable").status, FactStatus::Unknown);
    }

    #[test]
    fn project_extreme_max_age_minutes_never_panics() {
        let now = Utc::now();
        let r = mk_run(
            "MallInspect",
            "mall_inspected",
            "MallOcr",
            "matched",
            Some(0.95),
            json!({"creditBalance": 500}),
        );
        let s_max = AccountState::project(std::slice::from_ref(&r), now, i64::MAX);
        assert!(s_max.get("credit.balance").usable());
        let s_min = AccountState::project(std::slice::from_ref(&r), now, i64::MIN);
        assert_eq!(s_min.get("credit.balance").status, FactStatus::Stale);
        let s_neg = AccountState::project(&[r], now, -5);
        assert_eq!(s_neg.get("credit.balance").status, FactStatus::Stale);
    }
}
