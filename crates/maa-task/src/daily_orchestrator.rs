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
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static CHECKPOINT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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
    Annihilation,
    GenericFight,
    Award,
}

impl DailyStepKind {
    /// Returns true if this step can consume in-game resources (sanity, permits, credits, mail).
    pub fn is_consuming(self) -> bool {
        matches!(
            self,
            Self::MailClaim
                | Self::MallCredit
                | Self::Recruit
                | Self::Annihilation
                | Self::GenericFight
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
            StepStatus::Completed
                | StepStatus::Skipped
                | StepStatus::AmbiguousUnknown
                | StepStatus::RedlineBlocked
        )
    }

    fn first_redline_blocked(&self, plan: &DailyPlan) -> Option<DailyStepKind> {
        for spec in &plan.steps {
            if self.status_of(spec.kind) == StepStatus::RedlineBlocked {
                return Some(spec.kind);
            }
        }
        self.statuses
            .iter()
            .find_map(|(&kind, &status)| (status == StepStatus::RedlineBlocked).then_some(kind))
    }

    /// Atomically persist the checkpoint to `path` (write unique sibling temp file + `sync_all` +
    /// atomic replace) so a crash, concurrent writer, or Windows overwrite never leaves a missing
    /// or corrupted checkpoint.
    pub fn save_atomic(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("create checkpoint dir {}: {e}", parent.display()))?;
            }
        }
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|e| format!("serialize daily checkpoint: {e}"))?;

        let (mut file, tmp_path) = create_unique_temp_checkpoint(path)?;
        let write_res = file
            .write_all(&bytes)
            .map_err(|e| format!("write temp checkpoint {}: {e}", tmp_path.display()))
            .and_then(|()| {
                file.sync_all()
                    .map_err(|e| format!("sync temp checkpoint {}: {e}", tmp_path.display()))
            });
        drop(file);
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        if let Err(err) = replace_file_atomic(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "rename temp checkpoint {} -> {}: {err}",
                tmp_path.display(),
                path.display()
            ));
        }
        Ok(())
    }

    /// Load and validate a checkpoint from `path`. Fails closed on any I/O or JSON parse error.
    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let raw =
            fs::read(path).map_err(|e| format!("read daily checkpoint {}: {e}", path.display()))?;
        serde_json::from_slice(&raw)
            .map_err(|e| format!("parse daily checkpoint {}: {e}", path.display()))
    }

    /// Load an existing checkpoint from `path`, or create a fresh one if `path` does not exist.
    /// Corrupt or unreadable existing files fail closed instead of silently resetting state.
    pub fn load_or_new(path: &Path, run_id: impl Into<String>) -> Result<Self, String> {
        match fs::read(path) {
            Ok(raw) => serde_json::from_slice(&raw)
                .map_err(|e| format!("parse daily checkpoint {}: {e}", path.display())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::new(run_id)),
            Err(e) => Err(format!("read daily checkpoint {}: {e}", path.display())),
        }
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

fn run_daily_plan_inner<F, P, E>(
    plan: &DailyPlan,
    checkpoint: &mut DailyCheckpoint,
    mut execute_step: F,
    mut persist: P,
) -> Result<DailyRunOutcome, E>
where
    F: FnMut(DailyStepKind, u32) -> StepExecutionResult,
    P: FnMut(&DailyCheckpoint) -> Result<(), E>,
{
    // Hard-redline lock: never silently resume past or re-run a checkpoint that previously
    // hit a hard redline until an operator explicitly clears or creates a new run.
    if let Some(failed_step) = checkpoint.first_redline_blocked(plan) {
        return Ok(DailyRunOutcome::Aborted {
            failed_step,
            reason: "redline_blocked_in_checkpoint".to_string(),
            redline: true,
        });
    }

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
                persist(checkpoint)?;
            }
            continue;
        }

        // Resumability & anti-double-spend invariant: never re-run Completed, Skipped,
        // AmbiguousUnknown, or RedlineBlocked steps.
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
                    persist(checkpoint)?;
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
                    persist(checkpoint)?;
                    break;
                }
                StepExecutionResult::Cancelled => {
                    checkpoint.audit_log.push(DailyAuditEntry {
                        step: spec.kind,
                        attempt,
                        status: StepStatus::Pending,
                        note: "cancelled".to_string(),
                    });
                    persist(checkpoint)?;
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
                    persist(checkpoint)?;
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
                    persist(checkpoint)?;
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
                    persist(checkpoint)?;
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
                        persist(checkpoint)?;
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
                            persist(checkpoint)?;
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
                            persist(checkpoint)?;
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

/// Execute (or resume) a [`DailyPlan`] using a caller-provided step runner and checkpoint.
pub fn run_daily_plan<F>(
    plan: &DailyPlan,
    checkpoint: &mut DailyCheckpoint,
    execute_step: F,
) -> Result<DailyRunOutcome, DailyPlanError>
where
    F: FnMut(DailyStepKind, u32) -> StepExecutionResult,
{
    plan.validate()?;
    run_daily_plan_inner(plan, checkpoint, execute_step, |_| Ok(()))
}

/// Execute (or resume) a [`DailyPlan`], atomically saving `checkpoint` to `checkpoint_path`
/// before the run and immediately after every step transition so crash recovery never replays
/// completed, ambiguous, or redline-blocked steps.
pub fn run_daily_plan_persisted<F>(
    plan: &DailyPlan,
    checkpoint: &mut DailyCheckpoint,
    checkpoint_path: &Path,
    execute_step: F,
) -> Result<DailyRunOutcome, String>
where
    F: FnMut(DailyStepKind, u32) -> StepExecutionResult,
{
    plan.validate().map_err(|e| e.to_string())?;
    checkpoint.save_atomic(checkpoint_path)?;

    let outcome = run_daily_plan_inner(plan, checkpoint, execute_step, |ckpt| {
        ckpt.save_atomic(checkpoint_path)
    })?;

    checkpoint.save_atomic(checkpoint_path)?;
    Ok(outcome)
}

fn unique_temp_checkpoint_path(path: &Path) -> PathBuf {
    let seq = CHECKPOINT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut tmp_name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from("daily_checkpoint.json"));
    tmp_name.push(format!(".tmp.{}.{seq}", std::process::id()));
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    }
}

fn create_unique_temp_checkpoint(path: &Path) -> Result<(fs::File, PathBuf), String> {
    for _ in 0..64 {
        let tmp_path = unique_temp_checkpoint_path(path);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(file) => return Ok((file, tmp_path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!(
                    "create temp checkpoint {}: {e}",
                    tmp_path.display()
                ));
            }
        }
    }
    Err(format!(
        "exhausted unique temp checkpoint names for {}",
        path.display()
    ))
}

#[cfg(windows)]
fn replace_file_atomic(src: &Path, dst: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;

    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(
            lp_existing_file_name: *const u16,
            lp_new_file_name: *const u16,
            dw_flags: u32,
        ) -> i32;
    }

    let src_wide: Vec<u16> = src.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst_wide: Vec<u16> = dst.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: Both pointers refer to valid null-terminated UTF-16 buffers that outlive the call.
    let ok = unsafe {
        MoveFileExW(
            src_wide.as_ptr(),
            dst_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(windows))]
fn replace_file_atomic(src: &Path, dst: &Path) -> io::Result<()> {
    fs::rename(src, dst)
}

#[cfg(test)]
mod atomic_save_tests {
    use super::*;

    #[test]
    fn unique_temp_checkpoint_paths_never_collide_in_same_process() {
        let base = Path::new("checkpoint.json");
        let p1 = unique_temp_checkpoint_path(base);
        let p2 = unique_temp_checkpoint_path(base);
        assert_ne!(p1, p2);
    }

    #[test]
    fn save_atomic_overwrites_cleanly_without_leftover_temps() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ckpt_path = dir.path().join("daily.json");

        let mut ckpt1 = DailyCheckpoint::new("run-1");
        ckpt1
            .statuses
            .insert(DailyStepKind::StartUp, StepStatus::Completed);
        ckpt1.save_atomic(&ckpt_path).expect("first save");

        let mut ckpt2 = DailyCheckpoint::new("run-2");
        ckpt2
            .statuses
            .insert(DailyStepKind::Award, StepStatus::Completed);
        ckpt2.save_atomic(&ckpt_path).expect("overwrite save");

        let loaded = DailyCheckpoint::load_from_path(&ckpt_path).expect("reload");
        assert_eq!(loaded.run_id, "run-2");
        assert_eq!(
            loaded.status_of(DailyStepKind::Award),
            StepStatus::Completed
        );

        let entries: Vec<_> = fs::read_dir(dir.path())
            .expect("read_dir")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(entries.len(), 1, "no leftover temp files expected");
    }
}
