//! `AccountState`: a provenance-tracked projection of what the daemon has actually observed.
//!
//! Facts come only from **completed** `*Inspect`-style runs' `NodeTrace.observation.params`
//! (and a few run-level outcomes). Each fact records where and when it was seen and how sure
//! the recogniser was. Nothing is inferred: a fact that was never observed is `Unknown`, one
//! older than the freshness window is `Stale`, and the same value seen by two separate runs
//! inside the window is `Confirmed`.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use maa_types::trace::NodeTrace;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const STATE_SCHEMA_ID: &str = "maa-rs/agent-state/1";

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
    "mail.claimable",
    "fight.ready",
];

fn param_map(task_type: &str, key: &str) -> Option<&'static str> {
    // `FightStart`'s `FightSanityGuard` only reads sanity *before* spending it. Never project
    // that value as `sanity.current`: only a future read-only `SanityInspect` run may produce
    // current/max sanity facts. Everything else stays Unknown until such a slice exists.
    if matches!(key, "currentSanity" | "maxSanity") && task_type != "SanityInspect" {
        return None;
    }
    Some(match key {
        "currentSanity" => "sanity.current",
        "maxSanity" => "sanity.max",
        "creditBalance" => "credit.balance",
        "purchasable" => "mall.purchasable",
        "tags" => "recruit.tags",
        "manualReviewRequired" => "recruit.manual_review_required",
        "roomsDetected" => "infrast.rooms",
        _ => return None,
    })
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
                let Some(at) = DateTime::parse_from_rfc3339(&t.ts)
                    .ok()
                    .map(|d| d.with_timezone(&Utc))
                else {
                    continue;
                };
                let src = Source {
                    run_id: t.run_id.clone(),
                    task_type: task_type.clone(),
                    seq: t.seq,
                    frame_id: t.frame_id.clone(),
                    observed_at: t.ts.clone(),
                };
                if let Value::Object(params) = &t.observation.params {
                    for (k, v) in params {
                        if let Some(fact) = param_map(&task_type, k) {
                            obs.push((fact.into(), v.clone(), confidence(t), src.clone(), at));
                        }
                    }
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
                let at = DateTime::parse_from_rfc3339(&last.ts)
                    .ok()
                    .map(|d| d.with_timezone(&Utc));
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
        let window = Duration::minutes(max_age_minutes);
        let mut state = Self::empty(now, max_age_minutes);
        for (key, value, conf, src, at) in obs {
            let fresh = now - at <= window;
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
