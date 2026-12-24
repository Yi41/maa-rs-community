//! Resumable, fail-safe Daily Routine Orchestrator ("一键长草") for `maa-task`.
//!
//! Coordinates the full Arknights daily pipeline (`StartUp` → `MailClaim` → `InfrastCollect` →
//! `InfrastShift` → `MallCredit` → `Recruit` → `GenericFight` → `Award`) with strict safety
//! invariants:
//! - **Conservative defaults**: Consuming steps (`MailClaim`, `MallCredit`, `Recruit`,
//!   `GenericFight`) are disabled by default until explicitly opted in.
//! - **Hard redline immediate abort**: Any `RedlineBlocked`, `Disconnected`, or `Cancelled`
//!   outcome aborts the entire pipeline immediately regardless of per-step skip/retry policies.
//! - **No double-spend on ambiguous writes**: An `AmbiguousUnknown` outcome on a consuming step
//!   NEVER auto-retries and is permanently marked non-retriable in the [`DailyCheckpoint`].
//! - **Resumable checkpoints**: Resuming from a persisted [`DailyCheckpoint`] skips all
//!   already-`Completed` and `AmbiguousUnknown` steps and runs only remaining pending work.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::generic_fight::{GenericFightConfigError, GenericFightPlan};
use crate::infrast_shift::{InfrastShiftConfig, InfrastShiftConfigError};

/// Hard ceiling on transient retries per step to prevent infinite loops.
pub const DAILY_MAX_STEP_RETRIES: u32 = 3;

/// Canonical daily routine steps in default execution order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DailyStepKind {
    StartUp,
    MailClaim,
    InfrastCollect,
    InfrastShift,
    MallCredit,
    Recruit,
    GenericFight,
    Award,
}

impl DailyStepKind {
    /// Returns true if this step can consume in-game resources (sanity, permits, credits, mail).
    pub fn is_consuming(self) -> bool {
        matches!(
            self,
            Self::MailClaim | Self::MallCredit | Self::Recruit | Self::GenericFight
        )
    }

    /// Standard ordered daily sequence.
    pub fn default_order() -> Vec<Self> {
        vec![
            Self::StartUp,
            Self::MailClaim,
            Self::InfrastCollect,
            Self::InfrastShift,
            Self::MallCredit,
            Self::Recruit,
            Self::GenericFight,
            Self::Award,
        ]
    }
}

/// How the orchestrator handles a non-redline transient failure on a step.
///
/// Note: Hard redlines (`RedlineBlocked`), `Disconnected`, `Cancelled`, and `AmbiguousUnknown`
/// on consuming steps ALWAYS override `SkipAndContinue` / `Retry*` and never auto-retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "policy", rename_all = "snake_case")]
pub enum StepFailurePolicy {
    #[default]
    AbortAll,
    SkipAndContinue,
    RetryThenSkip {
        max_retries: u32,
    },
    RetryThenAbort {
        max_retries: u32,
    },
}

/// Per-step configuration inside [`DailyPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyStepSpec {
    pub kind: DailyStepKind,
    pub enabled: bool,
    pub on_failure: StepFailurePolicy,
}

/// Configuration validation errors for [`DailyPlan`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DailyPlanError {
    #[error("daily plan contains duplicate step `{0:?}`")]
    DuplicateStep(DailyStepKind),
    #[error("retry cap {0} exceeds DAILY_MAX_STEP_RETRIES ({DAILY_MAX_STEP_RETRIES})")]
    RetryCapExceeded(u32),
    #[error("GenericFight is enabled but fight_plan is missing")]
    MissingFightPlan,
    #[error("invalid fight_plan: {0}")]
    InvalidFightPlan(#[from] GenericFightConfigError),
    #[error("invalid infrast_shift_config: {0}")]
    InvalidInfrastConfig(#[from] InfrastShiftConfigError),
}

/// Complete daily routine plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DailyPlan {
    pub steps: Vec<DailyStepSpec>,
    pub fight_plan: Option<GenericFightPlan>,
    pub infrast_shift_config: Option<InfrastShiftConfig>,
}

impl Default for DailyPlan {
    /// Conservative default: non-consuming steps enabled, consuming steps disabled until opted in.
    fn default() -> Self {
        let steps = DailyStepKind::default_order()
            .into_iter()
            .map(|kind| DailyStepSpec {
                kind,
                enabled: !kind.is_consuming(),
                on_failure: if kind == DailyStepKind::StartUp {
                    StepFailurePolicy::AbortAll
                } else {
                    StepFailurePolicy::SkipAndContinue
                },
            })
            .collect();
        Self {
            steps,
            fight_plan: None,
            infrast_shift_config: Some(InfrastShiftConfig::default()),
        }
    }
}

impl DailyPlan {
    pub fn validate(&self) -> Result<(), DailyPlanError> {
        let mut seen = std::collections::HashSet::new();
        let mut fight_enabled = false;
        for spec in &self.steps {
            if !seen.insert(spec.kind) {
                return Err(DailyPlanError::DuplicateStep(spec.kind));
            }
            match spec.on_failure {
                StepFailurePolicy::RetryThenSkip { max_retries }
                | StepFailurePolicy::RetryThenAbort { max_retries } => {
                    if max_retries > DAILY_MAX_STEP_RETRIES {
                        return Err(DailyPlanError::RetryCapExceeded(max_retries));
                    }
                }
                StepFailurePolicy::AbortAll | StepFailurePolicy::SkipAndContinue => {}
            }
            if spec.kind == DailyStepKind::GenericFight && spec.enabled {
                fight_enabled = true;
            }
        }
        if fight_enabled {
            let Some(fp) = self.fight_plan.as_ref() else {
                return Err(DailyPlanError::MissingFightPlan);
            };
            fp.validate()?;
        } else if let Some(fp) = self.fight_plan.as_ref() {
            fp.validate()?;
        }
        if let Some(cfg) = self.infrast_shift_config.as_ref() {
            cfg.validate()?;
        }
        Ok(())
    }
}

/// Execution result returned by a step runner for a single attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum StepExecutionResult {
    Completed {
        detail: String,
    },
    /// Safe no-op (e.g. inbox empty or no fatigued operators).
    Skipped {
        reason: String,
    },
    /// Recoverable transient failure (e.g. UI timeout / temporary occlusion) where no ambiguous
    /// consuming write occurred.
    TransientFailure {
        detail: String,
    },
    /// Ambiguous outcome after a consuming write crossed the dispatch boundary — MUST NEVER
    /// auto-retry and MUST be locked against replay on resume.
    AmbiguousUnknown {
        detail: String,
    },
    /// Hard safety redline triggered (e.g. Originite Prime prompt) — aborts entire daily run.
    RedlineBlocked {
        detail: String,
    },
    /// Device/window disconnected — aborts entire daily run cleanly.
    Disconnected {
        detail: String,
    },
    /// User/kill-switch cancellation — aborts entire daily run cleanly.
    Cancelled,
}

/// Persisted status of each step inside [`DailyCheckpoint`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Pending,
    Completed,
    Skipped,
    Failed,
    AmbiguousUnknown,
    RedlineBlocked,
}

/// Resumable checkpoint capturing step progress across pauses, disconnects, or restarts.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DailyCheckpoint {
    pub run_id: String,
    pub statuses: BTreeMap<DailyStepKind, StepStatus>,
    pub attempts: BTreeMap<DailyStepKind, u32>,
    pub audit_log: Vec<DailyAuditEntry>,
}

impl DailyCheckpoint {
    pub fn new(run_id: impl Into<String>) -> Self {
        Self {
            run_id: run_id.into(),
            ..Self::default()
        }
    }

    pub fn status_of(&self, kind: DailyStepKind) -> StepStatus {
        self.statuses
            .get(&kind)
            .copied()
            .unwrap_or(StepStatus::Pending)
    }

    fn is_settled_for_resume(&self, kind: DailyStepKind) -> bool {
        matches!(
            self.status_of(kind),
            StepStatus::Completed | StepStatus::Skipped | StepStatus::AmbiguousUnknown
        )
    }
}

/// Structured audit record for each daily step transition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyAuditEntry {
    pub step: DailyStepKind,
    pub attempt: u32,
    pub status: StepStatus,
    pub note: String,
}

/// Overall terminal status of a daily orchestration run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DailyRunOutcome {
    Completed {
        steps_completed: usize,
        steps_skipped: usize,
    },
    Aborted {
        failed_step: DailyStepKind,
        reason: String,
        redline: bool,
    },
    Cancelled {
        at_step: DailyStepKind,
    },
}

/// Execute (or resume) a [`DailyPlan`] using a caller-provided step runner and checkpoint.
pub fn run_daily_plan<F>(
    plan: &DailyPlan,
    checkpoint: &mut DailyCheckpoint,
    mut execute_step: F,
) -> Result<DailyRunOutcome, DailyPlanError>
where
    F: FnMut(DailyStepKind, u32) -> StepExecutionResult,
{
    plan.validate()?;

    for spec in &plan.steps {
        if !spec.enabled {
            if checkpoint.status_of(spec.kind) == StepStatus::Pending {
                checkpoint.statuses.insert(spec.kind, StepStatus::Skipped);
                checkpoint.audit_log.push(DailyAuditEntry {
                    step: spec.kind,
                    attempt: 0,
                    status: StepStatus::Skipped,
                    note: "disabled_by_plan".to_string(),
                });
            }
            continue;
        }

        // Resumability & anti-double-spend invariant: never re-run Completed, Skipped, or
        // AmbiguousUnknown steps.
        if checkpoint.is_settled_for_resume(spec.kind) {
            continue;
        }

        let max_retries = match spec.on_failure {
            StepFailurePolicy::RetryThenSkip { max_retries }
            | StepFailurePolicy::RetryThenAbort { max_retries } => max_retries,
            StepFailurePolicy::AbortAll | StepFailurePolicy::SkipAndContinue => 0,
        };

        let mut retries_used = 0u32;
        loop {
            let attempt = checkpoint.attempts.get(&spec.kind).copied().unwrap_or(0) + 1;
            checkpoint.attempts.insert(spec.kind, attempt);

            match execute_step(spec.kind, attempt) {
                StepExecutionResult::Completed { detail } => {
                    checkpoint.statuses.insert(spec.kind, StepStatus::Completed);
                    checkpoint.audit_log.push(DailyAuditEntry {
                        step: spec.kind,
                        attempt,
                        status: StepStatus::Completed,
                        note: detail,
                    });
                    break;
                }
                StepExecutionResult::Skipped { reason } => {
                    checkpoint.statuses.insert(spec.kind, StepStatus::Skipped);
                    checkpoint.audit_log.push(DailyAuditEntry {
                        step: spec.kind,
                        attempt,
                        status: StepStatus::Skipped,
                        note: reason,
                    });
                    break;
                }
                StepExecutionResult::Cancelled => {
                    checkpoint.audit_log.push(DailyAuditEntry {
                        step: spec.kind,
                        attempt,
                        status: StepStatus::Pending,
                        note: "cancelled".to_string(),
                    });
                    return Ok(DailyRunOutcome::Cancelled { at_step: spec.kind });
                }
                StepExecutionResult::Disconnected { detail } => {
                    checkpoint.statuses.insert(spec.kind, StepStatus::Failed);
                    checkpoint.audit_log.push(DailyAuditEntry {
                        step: spec.kind,
                        attempt,
                        status: StepStatus::Failed,
                        note: format!("disconnected: {detail}"),
                    });
                    return Ok(DailyRunOutcome::Aborted {
                        failed_step: spec.kind,
                        reason: format!("disconnected: {detail}"),
                        redline: false,
                    });
                }
                StepExecutionResult::RedlineBlocked { detail } => {
                    checkpoint
                        .statuses
                        .insert(spec.kind, StepStatus::RedlineBlocked);
                    checkpoint.audit_log.push(DailyAuditEntry {
                        step: spec.kind,
                        attempt,
                        status: StepStatus::RedlineBlocked,
                        note: detail.clone(),
                    });
                    return Ok(DailyRunOutcome::Aborted {
                        failed_step: spec.kind,
                        reason: detail,
                        redline: true,
                    });
                }
                StepExecutionResult::AmbiguousUnknown { detail } => {
                    // NEVER auto-retry an ambiguous write; lock it in checkpoint and abort if
                    // consuming or AbortAll, or skip only if explicitly non-consuming + Skip.
                    checkpoint
                        .statuses
                        .insert(spec.kind, StepStatus::AmbiguousUnknown);
                    checkpoint.audit_log.push(DailyAuditEntry {
                        step: spec.kind,
                        attempt,
                        status: StepStatus::AmbiguousUnknown,
                        note: detail.clone(),
                    });
                    if spec.kind.is_consuming()
                        || matches!(
                            spec.on_failure,
                            StepFailurePolicy::AbortAll | StepFailurePolicy::RetryThenAbort { .. }
                        )
                    {
                        return Ok(DailyRunOutcome::Aborted {
                            failed_step: spec.kind,
                            reason: format!("ambiguous_unknown: {detail}"),
                            redline: false,
                        });
                    }
                    break;
                }
                StepExecutionResult::TransientFailure { detail } => {
                    if retries_used < max_retries {
                        retries_used += 1;
                        checkpoint.audit_log.push(DailyAuditEntry {
                            step: spec.kind,
                            attempt,
                            status: StepStatus::Pending,
                            note: format!("transient_retry {retries_used}/{max_retries}: {detail}"),
                        });
                        continue;
                    }
                    match spec.on_failure {
                        StepFailurePolicy::SkipAndContinue
                        | StepFailurePolicy::RetryThenSkip { .. } => {
                            checkpoint.statuses.insert(spec.kind, StepStatus::Skipped);
                            checkpoint.audit_log.push(DailyAuditEntry {
                                step: spec.kind,
                                attempt,
                                status: StepStatus::Skipped,
                                note: format!("skipped_after_failure: {detail}"),
                            });
                            break;
                        }
                        StepFailurePolicy::AbortAll | StepFailurePolicy::RetryThenAbort { .. } => {
                            checkpoint.statuses.insert(spec.kind, StepStatus::Failed);
                            checkpoint.audit_log.push(DailyAuditEntry {
                                step: spec.kind,
                                attempt,
                                status: StepStatus::Failed,
                                note: detail.clone(),
                            });
                            return Ok(DailyRunOutcome::Aborted {
                                failed_step: spec.kind,
                                reason: detail,
                                redline: false,
                            });
                        }
                    }
                }
            }
        }
    }

    let steps_completed = checkpoint
        .statuses
        .values()
        .filter(|&&s| s == StepStatus::Completed)
        .count();
    let steps_skipped = checkpoint
        .statuses
        .values()
        .filter(|&&s| s == StepStatus::Skipped)
        .count();

    Ok(DailyRunOutcome::Completed {
        steps_completed,
        steps_skipped,
    })
}
