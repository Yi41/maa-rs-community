use maa_task::daily_orchestrator::{
    run_daily_plan, run_daily_plan_persisted, DailyCheckpoint, DailyPlan, DailyPlanError,
    DailyRunOutcome, DailyStepKind, DailyStepSpec, StepExecutionResult, StepFailurePolicy,
    StepStatus,
};
use maa_task::generic_fight::GenericFightPlan;

#[test]
fn default_plan_is_conservative_and_runs_only_non_consuming_steps() {
    let plan = DailyPlan::default();
    let mut cp = DailyCheckpoint::new("run-default-1");
    let mut executed = Vec::new();

    let out = run_daily_plan(&plan, &mut cp, |step, _attempt| {
        executed.push(step);
        StepExecutionResult::Completed {
            detail: format!("ok:{:?}", step),
        }
    })
    .expect("valid plan");

    assert_eq!(
        executed,
        vec![
            DailyStepKind::StartUp,
            DailyStepKind::InfrastCollect,
            DailyStepKind::InfrastShift,
            DailyStepKind::Award,
        ]
    );
    assert_eq!(
        out,
        DailyRunOutcome::Completed {
            steps_completed: 4,
            steps_skipped: 4,
        }
    );
}

#[test]
fn redline_always_aborts_immediately_even_when_step_policy_is_skip() {
    let mut plan = DailyPlan::default();
    for s in &mut plan.steps {
        if s.kind == DailyStepKind::GenericFight {
            s.enabled = true;
            s.on_failure = StepFailurePolicy::SkipAndContinue;
        }
    }
    plan.fight_plan = Some(GenericFightPlan::for_stage("CE-6", 2));

    let mut cp = DailyCheckpoint::new("run-redline-1");
    let mut seen = Vec::new();
    let out = run_daily_plan(&plan, &mut cp, |step, _| {
        seen.push(step);
        if step == DailyStepKind::GenericFight {
            StepExecutionResult::RedlineBlocked {
                detail: "originite_prime_prompt".to_string(),
            }
        } else {
            StepExecutionResult::Completed {
                detail: "ok".to_string(),
            }
        }
    })
    .expect("valid plan");

    assert_eq!(
        out,
        DailyRunOutcome::Aborted {
            failed_step: DailyStepKind::GenericFight,
            reason: "originite_prime_prompt".to_string(),
            redline: true,
        }
    );
    assert_eq!(
        cp.status_of(DailyStepKind::GenericFight),
        StepStatus::RedlineBlocked
    );
    // Award after GenericFight MUST NOT have executed
    assert!(!seen.contains(&DailyStepKind::Award));
}

#[test]
fn ambiguous_consuming_write_never_auto_retries_and_is_not_replayed_on_resume() {
    let plan = DailyPlan {
        steps: vec![
            DailyStepSpec {
                kind: DailyStepKind::StartUp,
                enabled: true,
                on_failure: StepFailurePolicy::AbortAll,
            },
            DailyStepSpec {
                kind: DailyStepKind::MallCredit,
                enabled: true,
                on_failure: StepFailurePolicy::RetryThenSkip { max_retries: 3 },
            },
            DailyStepSpec {
                kind: DailyStepKind::Award,
                enabled: true,
                on_failure: StepFailurePolicy::SkipAndContinue,
            },
        ],
        fight_plan: None,
        infrast_shift_config: None,
    };

    let mut cp = DailyCheckpoint::new("run-ambig-1");
    let mut mall_attempts = 0u32;

    let first = run_daily_plan(&plan, &mut cp, |step, _| match step {
        DailyStepKind::StartUp => StepExecutionResult::Completed {
            detail: "ok".to_string(),
        },
        DailyStepKind::MallCredit => {
            mall_attempts += 1;
            StepExecutionResult::AmbiguousUnknown {
                detail: "adb_disconnect_after_buy_click".to_string(),
            }
        }
        DailyStepKind::Award => panic!("Award must not run after ambiguous consuming abort"),
        _ => unreachable!(),
    })
    .expect("valid plan");

    assert_eq!(
        mall_attempts, 1,
        "ambiguous consuming step must never auto-retry"
    );
    assert!(matches!(
        first,
        DailyRunOutcome::Aborted {
            failed_step: DailyStepKind::MallCredit,
            redline: false,
            ..
        }
    ));
    assert_eq!(
        cp.status_of(DailyStepKind::MallCredit),
        StepStatus::AmbiguousUnknown
    );

    // Resume from persisted checkpoint JSON -> skips StartUp (Completed) AND MallCredit (AmbiguousUnknown), runs ONLY Award
    let serialized = serde_json::to_string(&cp).expect("serialize checkpoint");
    let mut resumed_cp: DailyCheckpoint =
        serde_json::from_str(&serialized).expect("deserialize checkpoint");
    let mut resumed_steps = Vec::new();
    let second = run_daily_plan(&plan, &mut resumed_cp, |step, _| {
        resumed_steps.push(step);
        StepExecutionResult::Completed {
            detail: "ok".to_string(),
        }
    })
    .expect("valid plan");

    assert_eq!(resumed_steps, vec![DailyStepKind::Award]);
    assert_eq!(
        second,
        DailyRunOutcome::Completed {
            steps_completed: 2,
            steps_skipped: 0,
        }
    );
}

#[test]
fn transient_retry_and_cancel_resume_work_cleanly() {
    let plan = DailyPlan {
        steps: vec![
            DailyStepSpec {
                kind: DailyStepKind::StartUp,
                enabled: true,
                on_failure: StepFailurePolicy::AbortAll,
            },
            DailyStepSpec {
                kind: DailyStepKind::InfrastShift,
                enabled: true,
                on_failure: StepFailurePolicy::RetryThenAbort { max_retries: 2 },
            },
            DailyStepSpec {
                kind: DailyStepKind::Award,
                enabled: true,
                on_failure: StepFailurePolicy::SkipAndContinue,
            },
        ],
        fight_plan: None,
        infrast_shift_config: None,
    };

    let mut cp = DailyCheckpoint::new("run-retry-1");
    let first = run_daily_plan(&plan, &mut cp, |step, attempt| match step {
        DailyStepKind::StartUp => StepExecutionResult::Completed {
            detail: "ok".to_string(),
        },
        DailyStepKind::InfrastShift if attempt == 1 => StepExecutionResult::TransientFailure {
            detail: "pc_window_temporarily_occluded".to_string(),
        },
        DailyStepKind::InfrastShift => StepExecutionResult::Completed {
            detail: "shift_done".to_string(),
        },
        DailyStepKind::Award => StepExecutionResult::Cancelled,
        _ => unreachable!(),
    })
    .expect("valid");

    assert_eq!(
        first,
        DailyRunOutcome::Cancelled {
            at_step: DailyStepKind::Award
        }
    );
    assert_eq!(cp.attempts[&DailyStepKind::InfrastShift], 2);

    // Resume runs ONLY Award
    let mut resumed = Vec::new();
    let second = run_daily_plan(&plan, &mut cp, |step, _| {
        resumed.push(step);
        StepExecutionResult::Completed {
            detail: "award_claimed".to_string(),
        }
    })
    .expect("valid");
    assert_eq!(resumed, vec![DailyStepKind::Award]);
    assert_eq!(
        second,
        DailyRunOutcome::Completed {
            steps_completed: 3,
            steps_skipped: 0,
        }
    );
}

#[test]
fn validation_rejects_missing_fight_plan_and_excessive_retries() {
    let mut p1 = DailyPlan::default();
    p1.steps
        .iter_mut()
        .find(|s| s.kind == DailyStepKind::GenericFight)
        .unwrap()
        .enabled = true;
    assert_eq!(p1.validate(), Err(DailyPlanError::MissingFightPlan));

    let mut p2 = DailyPlan::default();
    p2.steps[0].on_failure = StepFailurePolicy::RetryThenAbort { max_retries: 99 };
    assert_eq!(p2.validate(), Err(DailyPlanError::RetryCapExceeded(99)));
}

#[test]
fn persisted_daily_plan_saves_atomically_after_each_step_and_survives_mid_run_crash() {
    let plan = DailyPlan {
        steps: vec![
            DailyStepSpec {
                kind: DailyStepKind::StartUp,
                enabled: true,
                on_failure: StepFailurePolicy::AbortAll,
            },
            DailyStepSpec {
                kind: DailyStepKind::MallCredit,
                enabled: true,
                on_failure: StepFailurePolicy::AbortAll,
            },
            DailyStepSpec {
                kind: DailyStepKind::Award,
                enabled: true,
                on_failure: StepFailurePolicy::SkipAndContinue,
            },
        ],
        fight_plan: None,
        infrast_shift_config: None,
    };

    let tmp_dir =
        std::env::temp_dir().join(format!("maa_daily_step_persist_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let ckpt_path = tmp_dir.join("daily_checkpoint.json");

    let mut cp = DailyCheckpoint::new("run-crash-mid");
    let crash_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_daily_plan_persisted(&plan, &mut cp, &ckpt_path, |step, _| match step {
            DailyStepKind::StartUp => StepExecutionResult::Completed {
                detail: "started".to_string(),
            },
            DailyStepKind::MallCredit => {
                // Before MallCredit finishes, StartUp MUST already be persisted on disk.
                let on_disk = DailyCheckpoint::load_from_path(&ckpt_path)
                    .expect("checkpoint must already be persisted after StartUp");
                assert_eq!(
                    on_disk.status_of(DailyStepKind::StartUp),
                    StepStatus::Completed
                );
                assert_eq!(
                    on_disk.status_of(DailyStepKind::MallCredit),
                    StepStatus::Pending
                );
                panic!("simulated crash during step 2");
            }
            _ => unreachable!(),
        })
    }));
    assert!(crash_res.is_err(), "simulated crash must unwind");

    // Reload from disk and resume: StartUp must NOT be replayed.
    let mut recovered = DailyCheckpoint::load_from_path(&ckpt_path).expect("load persisted ckpt");
    assert_eq!(
        recovered.status_of(DailyStepKind::StartUp),
        StepStatus::Completed
    );
    let mut replayed = Vec::new();
    let resumed_out = run_daily_plan_persisted(&plan, &mut recovered, &ckpt_path, |step, _| {
        replayed.push(step);
        StepExecutionResult::Completed {
            detail: "ok".to_string(),
        }
    })
    .expect("resume succeeds");
    assert_eq!(
        replayed,
        vec![DailyStepKind::MallCredit, DailyStepKind::Award]
    );
    assert_eq!(
        resumed_out,
        DailyRunOutcome::Completed {
            steps_completed: 3,
            steps_skipped: 0,
        }
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn resume_locks_redline_blocked_checkpoint_without_replaying_any_step() {
    let mut plan = DailyPlan::default();
    for s in &mut plan.steps {
        if s.kind == DailyStepKind::GenericFight {
            s.enabled = true;
        }
    }
    plan.fight_plan = Some(GenericFightPlan::for_stage("CE-6", 1));

    let tmp_dir =
        std::env::temp_dir().join(format!("maa_daily_redline_lock_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let ckpt_path = tmp_dir.join("daily_checkpoint.json");

    let mut cp = DailyCheckpoint::new("run-redline-lock");
    let first = run_daily_plan_persisted(&plan, &mut cp, &ckpt_path, |step, _| {
        if step == DailyStepKind::GenericFight {
            StepExecutionResult::RedlineBlocked {
                detail: "StoneConfirm".to_string(),
            }
        } else {
            StepExecutionResult::Completed {
                detail: "ok".to_string(),
            }
        }
    })
    .expect("persisted run");
    assert_eq!(
        first,
        DailyRunOutcome::Aborted {
            failed_step: DailyStepKind::GenericFight,
            reason: "StoneConfirm".to_string(),
            redline: true,
        }
    );

    let mut reloaded = DailyCheckpoint::load_from_path(&ckpt_path).expect("reload ckpt");
    assert_eq!(
        reloaded.status_of(DailyStepKind::GenericFight),
        StepStatus::RedlineBlocked
    );

    let mut resumed_steps = Vec::new();
    let second = run_daily_plan_persisted(&plan, &mut reloaded, &ckpt_path, |step, _| {
        resumed_steps.push(step);
        StepExecutionResult::Completed {
            detail: "should_never_run".to_string(),
        }
    })
    .expect("resume returns redline abort");
    assert!(
        resumed_steps.is_empty(),
        "resuming a RedlineBlocked checkpoint must not execute any step"
    );
    assert_eq!(
        second,
        DailyRunOutcome::Aborted {
            failed_step: DailyStepKind::GenericFight,
            reason: "redline_blocked_in_checkpoint".to_string(),
            redline: true,
        }
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
