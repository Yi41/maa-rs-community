//! Cross-layer Policy hardening tests: real `RecordingSurface` -> `DeviceWriteExecutor` ->
//! `PolicyStore` reservations/commits/rollbacks, including same-run replay, altered
//! task_id/command_id, concurrency, explicit zero-write rollback and daemon reload.

use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use maa_controller::{
    Controller, FightStartPhase, InputDispatchResult, InputDispatchStatus, MockController,
    SurfaceSession, WriteAuthorization,
};
use maa_types::policy::{
    AutoGrant, GrantConditions, GrantRequest, GrantScope, PolicyBudget, PolicyRequest,
};

use super::policy::{GrantLeaseBinding, PolicyStore};
use super::{ArtifactStore, DeviceWriteAction, DeviceWriteExecutor, RecordingSurface};

const PRODUCT: &str = "聚酸酯";

struct MallEnv {
    _state: tempfile::TempDir,
    state_dir: PathBuf,
    policy: Arc<PolicyStore>,
    executor: Arc<DeviceWriteExecutor>,
    artifacts: Arc<ArtifactStore>,
    session: Arc<SurfaceSession>,
    controller: Arc<MockController>,
    grant: AutoGrant,
    actor: String,
    holder: String,
}

fn issue_mall_grant(policy: &PolicyStore, subject: &str, holder: &str, count: u64) -> AutoGrant {
    let req = GrantRequest {
        capability: "mall:buy_credit".into(),
        subject: subject.into(),
        scope: GrantScope::Session,
        budget: PolicyBudget {
            count: Some(count),
            ..PolicyBudget::default()
        },
        conditions: GrantConditions {
            allowed_task_types: vec!["MallBuyCredit".into()],
            ..GrantConditions::default()
        },
        ..GrantRequest::default()
    };
    policy
        .grant_bound(
            req,
            "human",
            None,
            Some(GrantLeaseBinding {
                lease_holder: holder.into(),
                epoch: 1,
            }),
        )
        .expect("mall grant")
}

impl MallEnv {
    fn new() -> Self {
        Self::new_subject("human", "human", 20)
    }

    fn new_ai() -> Self {
        // AI lease-bound consuming grants require count=1 for non-fight capabilities.
        Self::new_subject("ai", "ai", 1)
    }

    fn new_subject(subject: &str, holder: &str, count: u64) -> Self {
        let state = tempfile::tempdir().unwrap();
        let policy = Arc::new(PolicyStore::load(state.path(), true));
        let executor = Arc::new(DeviceWriteExecutor::new(policy.clone()));
        let artifacts = Arc::new(ArtifactStore::new(state.path()));
        let controller = Arc::new(MockController::new(Vec::new()));
        let dyn_ctrl: Arc<dyn Controller> = controller.clone();
        let session = Arc::new(SurfaceSession::from_controller(
            "mock",
            Some("mock".into()),
            dyn_ctrl,
        ));
        session.connect().unwrap();
        let grant = issue_mall_grant(&policy, subject, holder, count);
        Self {
            state_dir: state.path().to_path_buf(),
            _state: state,
            policy,
            executor,
            artifacts,
            session,
            controller,
            grant,
            actor: subject.into(),
            holder: holder.into(),
        }
    }

    fn surface(&self, run_id: &str, task_id: i32, seq: u64) -> Arc<RecordingSurface> {
        self.surface_with_executor(&self.executor, run_id, task_id, seq)
    }

    fn surface_with_executor(
        &self,
        executor: &Arc<DeviceWriteExecutor>,
        run_id: &str,
        task_id: i32,
        seq: u64,
    ) -> Arc<RecordingSurface> {
        Arc::new(RecordingSurface {
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            inner: self.session.clone(),
            artifacts: self.artifacts.clone(),
            policy: self.policy.clone(),
            executor: executor.clone(),
            run_id: run_id.into(),
            task_id,
            task_type: "MallBuyCredit".into(),
            actor: self.actor.clone(),
            actor_kind: self.actor.clone(),
            lease_holder: self.holder.clone(),
            lease_epoch: 1,
            run_barrier: executor.stop_generation(),
            action_seq: std::sync::atomic::AtomicU64::new(seq),
            task_params: serde_json::json!({}),
        })
    }
}

#[derive(Clone, Copy)]
enum DispatchMode {
    Accepted,
    Unknown,
    Dropped,
}

fn run_mall(
    surface: &Arc<RecordingSurface>,
    price: u64,
    mode: DispatchMode,
) -> InputDispatchResult {
    let auth = WriteAuthorization::MallCreditPurchase {
        product: PRODUCT.into(),
        price,
    };
    let session = surface.inner.clone();
    let action = DeviceWriteAction::Tap { x: 120.0, y: 120.0 };
    match mode {
        DispatchMode::Accepted => {
            surface.execute_input("mall:buy_credit", action, Some(&auth), move |_| {
                session.dispatch_tap(120.0, 120.0)
            })
        }
        DispatchMode::Unknown => {
            surface.execute_input("mall:buy_credit", action, Some(&auth), |_| {
                InputDispatchResult::unknown("injected unknown dispatch")
            })
        }
        DispatchMode::Dropped => {
            surface.execute_input("mall:buy_credit", action, Some(&auth), |_| {
                InputDispatchResult::dropped("injected zero-write failure")
            })
        }
    }
}

fn last_audit_reason(policy: &PolicyStore, capability: &str) -> String {
    let status = policy.status(2000);
    status
        .recent_audit
        .iter()
        .find(|a| a.capability == capability && a.decision != "allowed")
        .map(|a| a.reason_code.clone())
        .unwrap_or_default()
}

fn mall_request(holder: &str, run_id: &str, command_id: &str, cost: f64) -> PolicyRequest {
    PolicyRequest {
        capability: "mall:buy_credit".into(),
        actor: holder.into(),
        source: "task_engine".into(),
        run_id: Some(run_id.into()),
        task_id: Some(1),
        task_type: Some("MallBuyCredit".into()),
        command_id: Some(command_id.into()),
        cost_units: cost,
        resource_kind: Some("credit_points".into()),
        mall_product: Some(PRODUCT.into()),
        mall_currency: Some("CreditPoint".into()),
        actor_kind: Some(holder.into()),
        lease_holder: Some(holder.into()),
        epoch: Some(1),
        ..PolicyRequest::default()
    }
}

#[test]
fn mall_same_run_same_command_replay_is_idempotent_and_has_zero_extra_device_write() {
    let env = MallEnv::new();
    let run = "mall-run-idem";
    let first = env.surface(run, 1, 0);
    let r1 = run_mall(&first, 30, DispatchMode::Accepted);
    assert_eq!(r1.status, InputDispatchStatus::Accepted);
    assert_eq!(env.controller.clicks().len(), 1);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().1, 30);
    assert_eq!(
        env.policy.mall_run_state(&env.grant.id, run),
        Some("committed")
    );

    // Same run + same task_id + same seq -> identical command_id and payload. The executor
    // ledger replays the stored terminal outcome without Policy re-reservation or a click.
    let replay = env.surface(run, 1, 0);
    let r2 = run_mall(&replay, 30, DispatchMode::Accepted);
    assert_eq!(r2.status, InputDispatchStatus::Accepted);
    assert_eq!(
        env.controller.clicks().len(),
        1,
        "same command_id replay must not click again"
    );
    assert_eq!(env.policy.mall_daily_ledger_snapshot().1, 30);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().2, 0);
    assert_eq!(
        env.policy.mall_run_state(&env.grant.id, run),
        Some("committed")
    );
}

#[test]
fn mall_second_purchase_same_run_with_different_command_or_task_is_denied_zero_write() {
    let env = MallEnv::new();
    let run = "mall-run-dup";
    let first = env.surface(run, 1, 0);
    let r1 = run_mall(&first, 30, DispatchMode::Accepted);
    assert_eq!(r1.status, InputDispatchStatus::Accepted);
    assert_eq!(env.controller.clicks().len(), 1);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().1, 30);

    // 1) Same run and same task_id, but next action_seq -> new command_id.
    let same_task_next_seq = env.surface(run, 1, 1);
    let r2 = run_mall(&same_task_next_seq, 30, DispatchMode::Accepted);
    assert_eq!(r2.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(env.controller.clicks().len(), 1);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().1, 30);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().2, 0);
    assert_eq!(
        last_audit_reason(&env.policy, "mall:buy_credit"),
        "mall_run_already_purchased"
    );

    // 2) Same run, changed task_id (new command_id).
    let changed_task = env.surface(run, 2, 0);
    let r3 = run_mall(&changed_task, 30, DispatchMode::Accepted);
    assert_eq!(r3.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(env.controller.clicks().len(), 1);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().1, 30);
    assert_eq!(
        last_audit_reason(&env.policy, "mall:buy_credit"),
        "mall_run_already_purchased"
    );

    // 3) Same run, changed task_id AND changed action_seq -> yet another command_id.
    let changed_both = env.surface(run, 9, 7);
    let r4 = run_mall(&changed_both, 30, DispatchMode::Accepted);
    assert_eq!(r4.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(env.controller.clicks().len(), 1);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().1, 30);
    assert_eq!(
        env.policy.mall_run_state(&env.grant.id, run),
        Some("committed")
    );
}

#[test]
fn mall_ai_run_scoped_second_purchase_is_denied_zero_write() {
    let env = MallEnv::new_ai();
    let run = "mall-ai-run";
    let first = env.surface(run, 1, 0);
    let r1 = run_mall(&first, 40, DispatchMode::Accepted);
    assert_eq!(r1.status, InputDispatchStatus::Accepted);
    assert_eq!(env.controller.clicks().len(), 1);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().1, 40);
    // AI lease-bound run would previously enter the run-covered path on the second write.
    let second = env.surface(run, 1, 1);
    let r2 = run_mall(&second, 40, DispatchMode::Accepted);
    assert_eq!(r2.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(env.controller.clicks().len(), 1);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().1, 40);
    assert_eq!(
        last_audit_reason(&env.policy, "mall:buy_credit"),
        "mall_run_already_purchased"
    );
}

#[test]
fn mall_concurrent_different_commands_same_run_only_one_reservation_and_one_click() {
    let env = MallEnv::new();
    let run = "mall-run-race";
    // Separate executors sharing one PolicyStore so both requests race into Policy::reserve
    // rather than serializing on the executor mutex.
    let exec_a = Arc::new(DeviceWriteExecutor::new(env.policy.clone()));
    let exec_b = Arc::new(DeviceWriteExecutor::new(env.policy.clone()));
    let surface_a = env.surface_with_executor(&exec_a, run, 11, 0);
    let surface_b = env.surface_with_executor(&exec_b, run, 22, 0);
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let handle_a = {
        let barrier = barrier.clone();
        std::thread::spawn(move || {
            barrier.wait();
            run_mall(&surface_a, 30, DispatchMode::Accepted)
        })
    };
    let handle_b = {
        let barrier = barrier.clone();
        std::thread::spawn(move || {
            barrier.wait();
            run_mall(&surface_b, 30, DispatchMode::Accepted)
        })
    };
    let ra = handle_a.join().unwrap();
    let rb = handle_b.join().unwrap();
    let statuses = [ra.status, rb.status];
    assert_eq!(
        statuses
            .iter()
            .filter(|s| **s == InputDispatchStatus::Accepted)
            .count(),
        1,
        "exactly one concurrent same-run purchase may succeed: {statuses:?}"
    );
    assert_eq!(
        statuses
            .iter()
            .filter(|s| **s == InputDispatchStatus::PermissionDenied)
            .count(),
        1,
        "the losing concurrent request must be denied: {statuses:?}"
    );
    assert_eq!(
        env.controller.clicks().len(),
        1,
        "only the winning reservation may perform a device click"
    );
    assert_eq!(env.policy.mall_daily_ledger_snapshot().1, 30);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().2, 0);
    assert_eq!(
        env.policy.mall_run_state(&env.grant.id, run),
        Some("committed")
    );
}

#[test]
fn mall_different_runs_same_grant_are_independent_and_concurrent_budget_never_exceeds_100() {
    let env = MallEnv::new();
    // First committed run: 30.
    let r1 = run_mall(&env.surface("mall-run-a", 1, 0), 30, DispatchMode::Accepted);
    assert_eq!(r1.status, InputDispatchStatus::Accepted);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().1, 30);
    assert_eq!(
        env.policy.mall_run_state(&env.grant.id, "mall-run-a"),
        Some("committed")
    );

    // Two different runs (same human grant) concurrently request 40 each with 30 already spent.
    // Maximum admissible total is 30 + 40 = 70 <= 100; the other 40 must be rejected by budget.
    let exec_a = Arc::new(DeviceWriteExecutor::new(env.policy.clone()));
    let exec_b = Arc::new(DeviceWriteExecutor::new(env.policy.clone()));
    let surface_a = env.surface_with_executor(&exec_a, "mall-run-b", 1, 0);
    let surface_b = env.surface_with_executor(&exec_b, "mall-run-c", 1, 0);
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let handle_a = {
        let barrier = barrier.clone();
        std::thread::spawn(move || {
            barrier.wait();
            run_mall(&surface_a, 40, DispatchMode::Accepted)
        })
    };
    let handle_b = {
        let barrier = barrier.clone();
        std::thread::spawn(move || {
            barrier.wait();
            run_mall(&surface_b, 40, DispatchMode::Accepted)
        })
    };
    let ra = handle_a.join().unwrap();
    let rb = handle_b.join().unwrap();
    let statuses = [ra.status, rb.status];
    assert_eq!(
        statuses
            .iter()
            .filter(|s| **s == InputDispatchStatus::Accepted)
            .count(),
        1,
        "budget allows only one 40-credit run after 30 spent: {statuses:?}"
    );
    assert_eq!(
        statuses
            .iter()
            .filter(|s| **s == InputDispatchStatus::PermissionDenied)
            .count(),
        1
    );
    assert_eq!(
        env.controller.clicks().len(),
        2,
        "first run + one winner click"
    );
    let spent_after_race = env.policy.mall_daily_ledger_snapshot().1;
    assert_eq!(spent_after_race, 70);
    assert!(spent_after_race <= 100);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().2, 0);

    // The remaining daily budget is 30; a 30 purchase is allowed, then a 10 purchase is not.
    let r_fill = run_mall(&env.surface("mall-run-d", 1, 0), 30, DispatchMode::Accepted);
    assert_eq!(r_fill.status, InputDispatchStatus::Accepted);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().1, 100);
    let r_over = run_mall(&env.surface("mall-run-e", 1, 0), 10, DispatchMode::Accepted);
    assert_eq!(r_over.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(env.controller.clicks().len(), 3);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().1, 100);
    assert_eq!(
        env.policy.mall_run_state(&env.grant.id, "mall-run-e"),
        None,
        "rejected budget request must not leave a run reservation record"
    );
}

#[test]
fn mall_rollback_only_allows_new_command_and_old_command_cannot_replay() {
    let env = MallEnv::new();
    let run = "mall-run-rb";
    let first = env.surface(run, 1, 0);
    let r1 = run_mall(&first, 30, DispatchMode::Dropped);
    assert_eq!(r1.status, InputDispatchStatus::Dropped);
    assert_eq!(env.controller.clicks().len(), 0);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().1, 0);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().2, 0);
    assert_eq!(
        env.policy.mall_run_state(&env.grant.id, run),
        Some("rolled_back")
    );

    // Same rolled-back command_id replay is handled by the executor terminal ledger: no click.
    let replay_old = env.surface(run, 1, 0);
    let r2 = run_mall(&replay_old, 30, DispatchMode::Accepted);
    assert_eq!(r2.status, InputDispatchStatus::Dropped);
    assert_eq!(env.controller.clicks().len(), 0);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().1, 0);
    assert_eq!(
        env.policy.mall_run_state(&env.grant.id, run),
        Some("rolled_back")
    );

    // Reusing the exact old command_id directly against Policy is also denied.
    let (direct_dec, direct_ticket) = env
        .policy
        .reserve(
            &mall_request(&env.holder, run, "task:mall-run-rb:1:1", 30.0),
            None,
        )
        .unwrap();
    assert!(!direct_dec.allowed);
    assert_eq!(direct_dec.reason_code, "mall_command_id_duplicate");
    assert!(direct_ticket.is_none());
    assert_eq!(env.controller.clicks().len(), 0);

    // A NEW command_id on the same run is admitted after the proven zero-write rollback.
    let retry = env.surface(run, 1, 1);
    let r3 = run_mall(&retry, 30, DispatchMode::Accepted);
    assert_eq!(r3.status, InputDispatchStatus::Accepted);
    assert_eq!(env.controller.clicks().len(), 1);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().1, 30);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().2, 0);
    assert_eq!(
        env.policy.mall_run_state(&env.grant.id, run),
        Some("committed")
    );
}

#[test]
fn mall_unknown_commits_conservatively_locks_run_and_rejects_second_command() {
    let env = MallEnv::new();
    let run = "mall-run-unknown";
    let first = env.surface(run, 1, 0);
    let r1 = run_mall(&first, 30, DispatchMode::Unknown);
    assert_eq!(r1.status, InputDispatchStatus::Unknown);
    assert_eq!(env.controller.clicks().len(), 0);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().1, 30);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().2, 0);
    assert_eq!(
        env.policy.mall_run_state(&env.grant.id, run),
        Some("unknown_committed")
    );

    let second = env.surface(run, 2, 0);
    let r2 = run_mall(&second, 30, DispatchMode::Accepted);
    assert_eq!(r2.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(env.controller.clicks().len(), 0);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().1, 30);
    assert_eq!(
        last_audit_reason(&env.policy, "mall:buy_credit"),
        "mall_run_already_purchased"
    );
    assert_eq!(
        env.policy.mall_run_state(&env.grant.id, run),
        Some("unknown_committed")
    );
}

#[test]
fn mall_zero_cost_units_still_fails_closed_with_zero_write() {
    let env = MallEnv::new();
    let run = "mall-zero";
    let surface = env.surface(run, 1, 0);
    let r = run_mall(&surface, 0, DispatchMode::Accepted);
    assert_eq!(r.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(env.controller.clicks().len(), 0);
    let (_, spent, pending) = env.policy.mall_daily_ledger_snapshot();
    assert_eq!((spent, pending), (0, 0));
    assert_eq!(env.policy.mall_run_state(&env.grant.id, run), None);

    // Even if a zero cost_units request reaches Policy, it fails closed before reserving.
    let (direct_dec, direct_ticket) = env
        .policy
        .reserve(&mall_request(&env.holder, run, "cmd-zero", 0.0), None)
        .unwrap();
    assert!(!direct_dec.allowed);
    assert_eq!(direct_dec.reason_code, "mall_price_untrusted");
    assert!(direct_ticket.is_none());
    assert_eq!(env.controller.clicks().len(), 0);
    let (_, spent, pending) = env.policy.mall_daily_ledger_snapshot();
    assert_eq!((spent, pending), (0, 0));
    assert_eq!(env.policy.mall_run_state(&env.grant.id, run), None);
}

#[test]
fn mall_restart_preserves_reserved_pending_and_committed_spend() {
    let env = MallEnv::new();
    let run = "mall-run-restart";
    let surface = env.surface(run, 1, 0);
    let auth = WriteAuthorization::MallCreditPurchase {
        product: PRODUCT.into(),
        price: 30,
    };
    let session = surface.inner.clone();
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let join = std::thread::spawn(move || {
        surface.execute_input(
            "mall:buy_credit",
            DeviceWriteAction::Tap { x: 120.0, y: 120.0 },
            Some(&auth),
            move |_| {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                session.dispatch_tap(120.0, 120.0)
            },
        )
    });
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("reservation persisted before dispatch");
    // Simulate a daemon restart while the reservation is still in flight.
    let during = PolicyStore::load(&env.state_dir, true);
    let (_, during_spent, during_pending) = during.mall_daily_ledger_snapshot();
    assert_eq!(during_spent, 0);
    assert_eq!(during_pending, 30, "Reserved pending must survive reload");
    assert_eq!(during.mall_run_state(&env.grant.id, run), Some("reserved"));
    // Reloaded daemon must still count the uncertain reservation against daily budget.
    let during_grant = issue_mall_grant(&during, "human", "human", 20);
    assert!(!during_grant.id.is_empty());
    let (over_dec, over_ticket) = during
        .reserve(
            &mall_request("human", "mall-run-new", "cmd-new", 80.0),
            None,
        )
        .unwrap();
    assert!(!over_dec.allowed);
    assert_eq!(over_dec.reason_code, "policy_budget_exhausted");
    assert!(over_ticket.is_none());
    drop(during);

    release_tx.send(()).unwrap();
    let outcome = join.join().unwrap();
    assert_eq!(outcome.status, InputDispatchStatus::Accepted);
    assert_eq!(env.controller.clicks().len(), 1);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().1, 30);
    assert_eq!(env.policy.mall_daily_ledger_snapshot().2, 0);

    // Simulate restart after Accepted: committed spend and run state remain durable.
    let after = PolicyStore::load(&env.state_dir, true);
    let (_, spent, pending) = after.mall_daily_ledger_snapshot();
    assert_eq!(spent, 30);
    assert_eq!(pending, 0);
    assert_eq!(after.mall_run_state(&env.grant.id, run), Some("committed"));
    let after_grant = issue_mall_grant(&after, "human", "human", 20);
    assert!(!after_grant.id.is_empty());
    let (after_dec, after_ticket) = after
        .reserve(
            &mall_request("human", "mall-run-after", "cmd-after", 80.0),
            None,
        )
        .unwrap();
    assert!(!after_dec.allowed);
    assert_eq!(after_dec.reason_code, "policy_budget_exhausted");
    assert!(after_ticket.is_none());
}

const FIGHT_PLAN_ID: &str = "plan-a";
const FIGHT_PLAN_HASH: &str = "hash-a";
const FIGHT_EPOCH: u64 = 7;

fn issue_fight_grant(policy: &PolicyStore, count: u64) -> AutoGrant {
    if count > 1 {
        policy.set_allow_ai_multi_run(true);
    }
    let req = GrantRequest {
        capability: "fight:start".into(),
        subject: "ai".into(),
        scope: GrantScope::TimeWindow,
        ttl_seconds: Some(300),
        budget: PolicyBudget {
            count: Some(count),
            ..PolicyBudget::default()
        },
        conditions: GrantConditions {
            allowed_task_types: vec!["FightStart".into()],
            ..GrantConditions::default()
        },
        plan_id: Some(FIGHT_PLAN_ID.into()),
        plan_hash: Some(FIGHT_PLAN_HASH.into()),
        max_runs: Some(count as u32),
        sanity_cost: Some(6),
        sanity_floor: Some(20),
        stage: Some("1-7".into()),
        ..GrantRequest::default()
    };
    policy
        .grant_bound(
            req,
            "human",
            None,
            Some(GrantLeaseBinding {
                lease_holder: "ai".into(),
                epoch: FIGHT_EPOCH,
            }),
        )
        .expect("fight grant")
}

struct FightEnv {
    _state: tempfile::TempDir,
    state_dir: PathBuf,
    policy: Arc<PolicyStore>,
    executor: Arc<DeviceWriteExecutor>,
    artifacts: Arc<ArtifactStore>,
    session: Arc<SurfaceSession>,
    controller: Arc<MockController>,
    grant: AutoGrant,
}

impl FightEnv {
    fn new(count: u64) -> Self {
        let state = tempfile::tempdir().unwrap();
        let policy = Arc::new(PolicyStore::load(state.path(), true));
        let executor = Arc::new(DeviceWriteExecutor::new(policy.clone()));
        let artifacts = Arc::new(ArtifactStore::new(state.path()));
        let controller = Arc::new(MockController::new(Vec::new()));
        let dyn_ctrl: Arc<dyn Controller> = controller.clone();
        let session = Arc::new(SurfaceSession::from_controller(
            "mock",
            Some("mock".into()),
            dyn_ctrl,
        ));
        session.connect().unwrap();
        let grant = issue_fight_grant(&policy, count);
        Self {
            state_dir: state.path().to_path_buf(),
            _state: state,
            policy,
            executor,
            artifacts,
            session,
            controller,
            grant,
        }
    }

    fn record_checkpoint(&self, checkpoint_id: &str, current: u32) {
        self.policy.record_sanity_checkpoint(
            checkpoint_id,
            FIGHT_PLAN_ID,
            FIGHT_PLAN_HASH,
            current,
            "ai",
            FIGHT_EPOCH,
        );
    }

    fn surface(
        &self,
        run_id: &str,
        task_id: i32,
        seq: u64,
        checkpoint_id: &str,
    ) -> Arc<RecordingSurface> {
        self.surface_on(
            &self.policy,
            &self.executor,
            run_id,
            task_id,
            seq,
            checkpoint_id,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn surface_on(
        &self,
        policy: &Arc<PolicyStore>,
        executor: &Arc<DeviceWriteExecutor>,
        run_id: &str,
        task_id: i32,
        seq: u64,
        checkpoint_id: &str,
    ) -> Arc<RecordingSurface> {
        self.surface_with_lease(
            policy,
            executor,
            run_id,
            task_id,
            seq,
            checkpoint_id,
            "ai",
            "ai",
            FIGHT_EPOCH,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn surface_with_lease(
        &self,
        policy: &Arc<PolicyStore>,
        executor: &Arc<DeviceWriteExecutor>,
        run_id: &str,
        task_id: i32,
        seq: u64,
        checkpoint_id: &str,
        lease_holder: &str,
        actor_kind: &str,
        lease_epoch: u64,
    ) -> Arc<RecordingSurface> {
        Arc::new(RecordingSurface {
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            inner: self.session.clone(),
            artifacts: self.artifacts.clone(),
            policy: policy.clone(),
            executor: executor.clone(),
            run_id: run_id.into(),
            task_id,
            task_type: "FightStart".into(),
            actor: actor_kind.into(),
            actor_kind: actor_kind.into(),
            lease_holder: lease_holder.into(),
            lease_epoch,
            run_barrier: executor.stop_generation(),
            action_seq: std::sync::atomic::AtomicU64::new(seq),
            task_params: serde_json::json!({
                "plan_id": FIGHT_PLAN_ID,
                "plan_hash": FIGHT_PLAN_HASH,
                "stage": "1-7",
                "sanity_cost": 6,
                "sanity_floor": 20,
                "checkpoint_run_id": checkpoint_id,
            }),
        })
    }
}

fn run_fight(
    surface: &Arc<RecordingSurface>,
    phase: FightStartPhase,
    sanity_current: Option<u64>,
    mode: DispatchMode,
) -> InputDispatchResult {
    let auth = WriteAuthorization::FightStart {
        phase,
        sanity_current,
    };
    let session = surface.inner.clone();
    let action = DeviceWriteAction::Tap { x: 110.0, y: 110.0 };
    match mode {
        DispatchMode::Accepted => {
            surface.execute_input("fight:start", action, Some(&auth), move |_| {
                session.dispatch_tap(110.0, 110.0)
            })
        }
        DispatchMode::Unknown => surface.execute_input("fight:start", action, Some(&auth), |_| {
            InputDispatchResult::unknown("injected unknown fight dispatch")
        }),
        DispatchMode::Dropped => surface.execute_input("fight:start", action, Some(&auth), |_| {
            InputDispatchResult::dropped("injected zero-write fight failure")
        }),
    }
}

fn fight_grant_used(policy: &PolicyStore, grant_id: &str) -> u64 {
    policy
        .status(10)
        .grants
        .into_iter()
        .find(|g| g.id == grant_id)
        .map(|g| g.used_count)
        .unwrap_or(0)
}

#[test]
fn corrupt_persisted_policy_state_fails_closed_for_mall_and_fight_reservations() {
    let state = tempfile::tempdir().unwrap();
    std::fs::write(state.path().join("policy.json"), b"{ not valid json").unwrap();
    let policy = PolicyStore::load(state.path(), true);

    // Mall: corrupt daily ledger/run state must not look like a fresh zero-spend day.
    let _mall_grant = issue_mall_grant(&policy, "human", "human", 1);
    let (mall_decision, mall_ticket) = policy
        .reserve(
            &mall_request("human", "mall-corrupt", "cmd-corrupt", 30.0),
            None,
        )
        .unwrap();
    assert!(!mall_decision.allowed);
    assert_eq!(mall_decision.reason_code, "mall_state_untrusted");
    assert!(mall_ticket.is_none());

    // Fight: corrupt persisted run state must refuse every phase=start.
    let fight_grant = issue_fight_grant(&policy, 1);
    policy.record_sanity_checkpoint("cp-corrupt", FIGHT_PLAN_ID, FIGHT_PLAN_HASH, 30, "ai", 7);
    let req = PolicyRequest {
        capability: "fight:start".into(),
        actor: "ai".into(),
        source: "task_engine".into(),
        run_id: Some("fight-corrupt".into()),
        task_id: Some(1),
        task_type: Some("FightStart".into()),
        command_id: Some("cmd-fight-corrupt".into()),
        actor_kind: Some("ai".into()),
        lease_holder: Some("ai".into()),
        epoch: Some(FIGHT_EPOCH),
        resource_kind: Some("fight_run".into()),
        fight_phase: Some("start".into()),
        plan_id: Some(FIGHT_PLAN_ID.into()),
        plan_hash: Some(FIGHT_PLAN_HASH.into()),
        stage: Some("1-7".into()),
        sanity_cost: Some(6),
        sanity_floor: Some(20),
        sanity_current: Some(30),
        checkpoint_run_id: Some("cp-corrupt".into()),
        ..PolicyRequest::default()
    };
    let (fight_decision, fight_ticket) = policy.reserve(&req, None).unwrap();
    assert!(!fight_decision.allowed);
    assert_eq!(fight_decision.reason_code, "fight_state_untrusted");
    assert!(fight_ticket.is_none());
    assert_eq!(
        policy.fight_start_state(&fight_grant.id, "fight-corrupt"),
        None
    );
}

#[test]
fn fight_prepare_is_free_and_does_not_consume_start_slot() {
    let env = FightEnv::new(1);
    env.record_checkpoint("cp-prep", 30);
    let prep = env.surface("fight-prep", 1, 0, "cp-prep");
    for _ in 0..3 {
        let r = run_fight(
            &prep,
            FightStartPhase::Prepare,
            Some(30),
            DispatchMode::Accepted,
        );
        assert_eq!(r.status, InputDispatchStatus::Accepted);
    }
    assert_eq!(
        env.controller.clicks().len(),
        3,
        "prepare taps are normal UI writes"
    );
    assert_eq!(fight_grant_used(&env.policy, &env.grant.id), 0);
    assert_eq!(
        env.policy.fight_start_state(&env.grant.id, "fight-prep"),
        None,
        "prepare must not reserve a start slot"
    );

    let start = env.surface("fight-prep", 1, 10, "cp-prep");
    let r = run_fight(
        &start,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(r.status, InputDispatchStatus::Accepted);
    assert_eq!(env.controller.clicks().len(), 4);
    assert_eq!(fight_grant_used(&env.policy, &env.grant.id), 1);
    assert_eq!(
        env.policy.fight_start_state(&env.grant.id, "fight-prep"),
        Some("committed")
    );
}

#[test]
fn fight_same_run_second_start_with_changed_command_or_task_is_denied_with_zero_click() {
    let env = FightEnv::new(1);
    env.record_checkpoint("cp-one", 30);
    let run = "fight-dup";
    let first = env.surface(run, 1, 0, "cp-one");
    let r1 = run_fight(
        &first,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(r1.status, InputDispatchStatus::Accepted);
    assert_eq!(env.controller.clicks().len(), 1);
    assert_eq!(fight_grant_used(&env.policy, &env.grant.id), 1);
    assert_eq!(
        env.policy.fight_start_state(&env.grant.id, run),
        Some("committed")
    );

    // Exact same command_id replay: executor ledger returns the stored Accepted outcome with
    // no second click and no second Policy charge.
    let replay = env.surface(run, 1, 0, "cp-one");
    let replay_result = run_fight(
        &replay,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(replay_result.status, InputDispatchStatus::Accepted);
    assert_eq!(env.controller.clicks().len(), 1);
    assert_eq!(fight_grant_used(&env.policy, &env.grant.id), 1);

    // Different command_id (same run/task, next action_seq).
    let second_cmd = env.surface(run, 1, 1, "cp-one");
    let r2 = run_fight(
        &second_cmd,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(r2.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(env.controller.clicks().len(), 1);
    assert_eq!(
        last_audit_reason(&env.policy, "fight:start"),
        "fight_run_already_started"
    );

    // Different task_id (also different command_id).
    let second_task = env.surface(run, 2, 0, "cp-one");
    let r3 = run_fight(
        &second_task,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(r3.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(env.controller.clicks().len(), 1);
    assert_eq!(
        last_audit_reason(&env.policy, "fight:start"),
        "fight_run_already_started"
    );

    // Different task_id and command_id, plus a fresh checkpoint with sanity restored as if the
    // fight had been abandoned and sanity refunded: the started run still may not restart.
    env.record_checkpoint("cp-two", 36);
    let second_both = env.surface(run, 3, 5, "cp-two");
    let r4 = run_fight(
        &second_both,
        FightStartPhase::Start,
        Some(36),
        DispatchMode::Accepted,
    );
    assert_eq!(r4.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(env.controller.clicks().len(), 1);
    assert_eq!(
        last_audit_reason(&env.policy, "fight:start"),
        "fight_run_already_started"
    );
    assert_eq!(fight_grant_used(&env.policy, &env.grant.id), 1);
    assert_eq!(
        env.policy.fight_start_state(&env.grant.id, run),
        Some("committed")
    );
}

#[test]
fn fight_unknown_start_permanently_locks_run_and_never_auto_retries() {
    let env = FightEnv::new(1);
    env.record_checkpoint("cp-unknown", 30);
    let run = "fight-unknown";
    let first = env.surface(run, 1, 0, "cp-unknown");
    let r1 = run_fight(
        &first,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Unknown,
    );
    assert_eq!(r1.status, InputDispatchStatus::Unknown);
    assert_eq!(env.controller.clicks().len(), 0);
    assert_eq!(fight_grant_used(&env.policy, &env.grant.id), 1);
    assert_eq!(
        env.policy.fight_start_state(&env.grant.id, run),
        Some("unknown_committed")
    );

    let replay = env.surface(run, 1, 0, "cp-unknown");
    let replay_result = run_fight(
        &replay,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Unknown,
    );
    assert_eq!(replay_result.status, InputDispatchStatus::Unknown);
    assert_eq!(env.controller.clicks().len(), 0);

    let second = env.surface(run, 2, 1, "cp-unknown");
    let r2 = run_fight(
        &second,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(r2.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(env.controller.clicks().len(), 0);
    assert_eq!(fight_grant_used(&env.policy, &env.grant.id), 1);
    assert_eq!(
        last_audit_reason(&env.policy, "fight:start"),
        "fight_run_already_started"
    );
    assert_eq!(
        env.policy.fight_start_state(&env.grant.id, run),
        Some("unknown_committed")
    );
}

#[test]
fn fight_rollback_requires_fresh_checkpoint_and_allows_new_command_retry() {
    let env = FightEnv::new(1);
    env.record_checkpoint("cp-old", 30);
    let run = "fight-rb";
    let first = env.surface(run, 1, 0, "cp-old");
    let r1 = run_fight(
        &first,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Dropped,
    );
    assert_eq!(r1.status, InputDispatchStatus::Dropped);
    assert_eq!(env.controller.clicks().len(), 0);
    assert_eq!(fight_grant_used(&env.policy, &env.grant.id), 0);
    assert_eq!(
        env.policy.fight_start_state(&env.grant.id, run),
        Some("rolled_back")
    );

    // Same rolled-back command_id replay cannot execute again (executor ledger terminal state).
    let replay_old = env.surface(run, 1, 0, "cp-old");
    let r2 = run_fight(
        &replay_old,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(r2.status, InputDispatchStatus::Dropped);
    assert_eq!(env.controller.clicks().len(), 0);
    assert_eq!(fight_grant_used(&env.policy, &env.grant.id), 0);

    // New command_id after zero-write rollback still needs a fresh checkpoint: the old one
    // stays claimed/consumed.
    let retry_old_cp = env.surface(run, 1, 1, "cp-old");
    let r3 = run_fight(
        &retry_old_cp,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(r3.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(env.controller.clicks().len(), 0);
    assert_eq!(
        last_audit_reason(&env.policy, "fight:start"),
        "fight_checkpoint_reused"
    );

    // Re-recording the exact same checkpoint id cannot re-arm it.
    env.record_checkpoint("cp-old", 27);
    let retry_rearmed = env.surface(run, 1, 2, "cp-old");
    let r4 = run_fight(
        &retry_rearmed,
        FightStartPhase::Start,
        Some(27),
        DispatchMode::Accepted,
    );
    assert_eq!(r4.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(env.controller.clicks().len(), 0);
    assert_eq!(
        last_audit_reason(&env.policy, "fight:start"),
        "fight_checkpoint_reused"
    );

    // A fresh SanityInspect checkpoint plus a new command_id is admitted after the proven
    // zero-write rollback.
    env.record_checkpoint("cp-new", 30);
    let retry_new = env.surface(run, 1, 3, "cp-new");
    let r5 = run_fight(
        &retry_new,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(r5.status, InputDispatchStatus::Accepted);
    assert_eq!(env.controller.clicks().len(), 1);
    assert_eq!(fight_grant_used(&env.policy, &env.grant.id), 1);
    assert_eq!(
        env.policy.fight_start_state(&env.grant.id, run),
        Some("committed")
    );
}

#[test]
fn fight_different_runs_are_independent_and_count_one_blocks_second_run() {
    let env = FightEnv::new(1);
    env.record_checkpoint("cp-run-a", 30);
    env.record_checkpoint("cp-run-b", 30);
    let a = env.surface("fight-run-a", 1, 0, "cp-run-a");
    let ra = run_fight(&a, FightStartPhase::Start, Some(30), DispatchMode::Accepted);
    assert_eq!(ra.status, InputDispatchStatus::Accepted);
    assert_eq!(env.controller.clicks().len(), 1);
    assert_eq!(fight_grant_used(&env.policy, &env.grant.id), 1);
    assert_eq!(
        env.policy.fight_start_state(&env.grant.id, "fight-run-a"),
        Some("committed")
    );

    let b = env.surface("fight-run-b", 1, 0, "cp-run-b");
    let rb = run_fight(&b, FightStartPhase::Start, Some(30), DispatchMode::Accepted);
    assert_eq!(rb.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(env.controller.clicks().len(), 1);
    assert_eq!(fight_grant_used(&env.policy, &env.grant.id), 1);
    assert_eq!(
        last_audit_reason(&env.policy, "fight:start"),
        "policy_budget_exhausted"
    );
    assert_eq!(
        env.policy.fight_start_state(&env.grant.id, "fight-run-b"),
        None
    );
}

#[test]
fn fight_multi_run_grant_charges_each_run_once_and_blocks_replay_separately() {
    let env = FightEnv::new(2);
    env.record_checkpoint("cp-r1", 30);
    env.record_checkpoint("cp-r2", 30);
    env.record_checkpoint("cp-r3", 30);
    let r1 = env.surface("fight-n1", 1, 0, "cp-r1");
    let d1 = run_fight(
        &r1,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(d1.status, InputDispatchStatus::Accepted);
    assert_eq!(fight_grant_used(&env.policy, &env.grant.id), 1);

    let r2 = env.surface("fight-n2", 1, 0, "cp-r2");
    let d2 = run_fight(
        &r2,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(d2.status, InputDispatchStatus::Accepted);
    assert_eq!(env.controller.clicks().len(), 2);
    assert_eq!(fight_grant_used(&env.policy, &env.grant.id), 2);
    assert_eq!(
        env.policy.fight_start_state(&env.grant.id, "fight-n1"),
        Some("committed")
    );
    assert_eq!(
        env.policy.fight_start_state(&env.grant.id, "fight-n2"),
        Some("committed")
    );

    // The already-started first run cannot be replayed with a new task/command.
    let replay1 = env.surface("fight-n1", 7, 4, "cp-r1");
    let dr = run_fight(
        &replay1,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(dr.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(env.controller.clicks().len(), 2);
    assert_eq!(fight_grant_used(&env.policy, &env.grant.id), 2);
    assert_eq!(
        last_audit_reason(&env.policy, "fight:start"),
        "fight_run_already_started"
    );

    // A third run is rejected by the grant's count budget, zero write.
    let r3 = env.surface("fight-n3", 1, 0, "cp-r3");
    let d3 = run_fight(
        &r3,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(d3.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(env.controller.clicks().len(), 2);
    assert_eq!(fight_grant_used(&env.policy, &env.grant.id), 2);
    assert_eq!(
        last_audit_reason(&env.policy, "fight:start"),
        "policy_budget_exhausted"
    );
    assert_eq!(
        env.policy.fight_start_state(&env.grant.id, "fight-n3"),
        None
    );
}

#[test]
fn fight_revoke_epoch_change_kill_switch_and_human_active_lease_deny_with_zero_click() {
    // Revoked grant.
    let revoked = FightEnv::new(1);
    revoked.record_checkpoint("cp-revoked", 30);
    revoked.policy.revoke(&revoked.grant.id, "human").unwrap();
    let s = revoked.surface("fight-revoked", 1, 0, "cp-revoked");
    let r = run_fight(&s, FightStartPhase::Start, Some(30), DispatchMode::Accepted);
    assert_eq!(r.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(revoked.controller.clicks().len(), 0);
    assert_eq!(fight_grant_used(&revoked.policy, &revoked.grant.id), 0);
    assert_eq!(
        last_audit_reason(&revoked.policy, "fight:start"),
        "policy_approval_required"
    );
    assert_eq!(
        revoked
            .policy
            .fight_start_state(&revoked.grant.id, "fight-revoked"),
        None
    );

    // Epoch changed after the grant/checkpoint were recorded.
    let epoch = FightEnv::new(1);
    epoch.record_checkpoint("cp-epoch", 30);
    let s = epoch.surface_with_lease(
        &epoch.policy,
        &epoch.executor,
        "fight-epoch",
        1,
        0,
        "cp-epoch",
        "ai",
        "ai",
        FIGHT_EPOCH + 1,
    );
    let r = run_fight(&s, FightStartPhase::Start, Some(30), DispatchMode::Accepted);
    assert_eq!(r.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(epoch.controller.clicks().len(), 0);
    assert_eq!(fight_grant_used(&epoch.policy, &epoch.grant.id), 0);
    assert_eq!(
        last_audit_reason(&epoch.policy, "fight:start"),
        "policy_approval_required"
    );
    assert_eq!(
        epoch
            .policy
            .fight_start_state(&epoch.grant.id, "fight-epoch"),
        None
    );

    // Kill switch latched.
    let killed = FightEnv::new(1);
    killed.record_checkpoint("cp-kill", 30);
    killed.policy.on_kill_switch();
    let s = killed.surface("fight-kill", 1, 0, "cp-kill");
    let r = run_fight(&s, FightStartPhase::Start, Some(30), DispatchMode::Accepted);
    assert_eq!(r.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(killed.controller.clicks().len(), 0);
    assert_eq!(fight_grant_used(&killed.policy, &killed.grant.id), 0);
    assert_eq!(
        last_audit_reason(&killed.policy, "fight:start"),
        "policy_approval_required"
    );
    assert_eq!(
        killed
            .policy
            .fight_start_state(&killed.grant.id, "fight-kill"),
        None
    );

    // Human holds the active lease: an AI write is rejected at the executor guard.
    let human = FightEnv::new(1);
    human.record_checkpoint("cp-human", 30);
    let s = human.surface_with_lease(
        &human.policy,
        &human.executor,
        "fight-human",
        1,
        0,
        "cp-human",
        "human",
        "ai",
        FIGHT_EPOCH,
    );
    let r = run_fight(&s, FightStartPhase::Start, Some(30), DispatchMode::Accepted);
    assert_eq!(r.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(human.controller.clicks().len(), 0);
    assert_eq!(fight_grant_used(&human.policy, &human.grant.id), 0);
    assert!(r
        .detail
        .as_deref()
        .is_some_and(|d| d.contains("ERR_HUMAN_LEASE_ACTIVE")));
}

#[test]
fn fight_restart_preserves_reserved_committed_and_unknown_start_locks() {
    let env = FightEnv::new(1);
    env.record_checkpoint("cp-restart", 30);
    let run = "fight-restart";
    let surface = env.surface(run, 1, 0, "cp-restart");
    let auth = WriteAuthorization::FightStart {
        phase: FightStartPhase::Start,
        sanity_current: Some(30),
    };
    let session = surface.inner.clone();
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let join = std::thread::spawn(move || {
        surface.execute_input(
            "fight:start",
            DeviceWriteAction::Tap { x: 110.0, y: 110.0 },
            Some(&auth),
            move |_| {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                session.dispatch_tap(110.0, 110.0)
            },
        )
    });
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("fight start reservation persisted before dispatch");

    // Restart while the start is Reserved.
    let during = Arc::new(PolicyStore::load(&env.state_dir, true));
    assert_eq!(
        during.fight_start_state(&env.grant.id, run),
        Some("reserved")
    );
    let during_exec = Arc::new(DeviceWriteExecutor::new(during.clone()));
    let s = env.surface_on(&during, &during_exec, run, 2, 0, "cp-restart");
    let denied = run_fight(&s, FightStartPhase::Start, Some(30), DispatchMode::Accepted);
    assert_eq!(denied.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(env.controller.clicks().len(), 0);
    assert_eq!(
        during.fight_start_state(&env.grant.id, run),
        Some("reserved")
    );
    drop(s);
    drop(during_exec);
    drop(during);

    release_tx.send(()).unwrap();
    let outcome = join.join().unwrap();
    assert_eq!(outcome.status, InputDispatchStatus::Accepted);
    assert_eq!(env.controller.clicks().len(), 1);
    assert_eq!(fight_grant_used(&env.policy, &env.grant.id), 1);
    assert_eq!(
        env.policy.fight_start_state(&env.grant.id, run),
        Some("committed")
    );

    // Restart after Accepted: the committed run start remains durable and locked.
    let after = Arc::new(PolicyStore::load(&env.state_dir, true));
    assert_eq!(
        after.fight_start_state(&env.grant.id, run),
        Some("committed")
    );
    let after_exec = Arc::new(DeviceWriteExecutor::new(after.clone()));
    let s = env.surface_on(&after, &after_exec, run, 2, 1, "cp-restart");
    let denied = run_fight(&s, FightStartPhase::Start, Some(30), DispatchMode::Accepted);
    assert_eq!(denied.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(env.controller.clicks().len(), 1);
    assert_eq!(
        after.fight_start_state(&env.grant.id, run),
        Some("committed")
    );

    // Restart after Unknown: the conservative unknown-committed lock also survives.
    let unknown_env = FightEnv::new(1);
    unknown_env.record_checkpoint("cp-restart-unknown", 30);
    let u = unknown_env.surface("fight-restart-unknown", 1, 0, "cp-restart-unknown");
    let ru = run_fight(&u, FightStartPhase::Start, Some(30), DispatchMode::Unknown);
    assert_eq!(ru.status, InputDispatchStatus::Unknown);
    assert_eq!(unknown_env.controller.clicks().len(), 0);
    let unknown_after = Arc::new(PolicyStore::load(&unknown_env.state_dir, true));
    assert_eq!(
        unknown_after.fight_start_state(&unknown_env.grant.id, "fight-restart-unknown"),
        Some("unknown_committed")
    );
    let unknown_exec = Arc::new(DeviceWriteExecutor::new(unknown_after.clone()));
    let s = unknown_env.surface_on(
        &unknown_after,
        &unknown_exec,
        "fight-restart-unknown",
        2,
        0,
        "cp-restart-unknown",
    );
    let denied = run_fight(&s, FightStartPhase::Start, Some(30), DispatchMode::Accepted);
    assert_eq!(denied.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(unknown_env.controller.clicks().len(), 0);
    assert_eq!(
        unknown_after.fight_start_state(&unknown_env.grant.id, "fight-restart-unknown"),
        Some("unknown_committed")
    );
}

// =============================================================================
// Policy P2: MAX_FIGHT_START_RUNS long-run state retention & safe pruning
// =============================================================================

fn issue_session_fight_grant(policy: &PolicyStore, count: u64) -> AutoGrant {
    if count > 1 {
        policy.set_allow_ai_multi_run(true);
    }
    let req = GrantRequest {
        capability: "fight:start".into(),
        subject: "ai".into(),
        scope: GrantScope::Session,
        budget: PolicyBudget {
            count: Some(count),
            ..PolicyBudget::default()
        },
        conditions: GrantConditions {
            allowed_task_types: vec!["FightStart".into()],
            ..GrantConditions::default()
        },
        plan_id: Some(FIGHT_PLAN_ID.into()),
        plan_hash: Some(FIGHT_PLAN_HASH.into()),
        max_runs: Some(count as u32),
        sanity_cost: Some(6),
        sanity_floor: Some(20),
        stage: Some("1-7".into()),
        ..GrantRequest::default()
    };
    policy
        .grant_bound(
            req,
            "human",
            None,
            Some(GrantLeaseBinding {
                lease_holder: "ai".into(),
                epoch: FIGHT_EPOCH,
            }),
        )
        .expect("session fight grant")
}

fn write_persisted_fight_records(
    state_dir: &std::path::Path,
    records: &serde_json::Map<String, serde_json::Value>,
) {
    let payload = serde_json::json!({
        "schema_version": 1,
        "persist_revision": 100,
        "grants": [],
        "daily_ledger": {},
        "fight_start_runs": serde_json::Value::Object(records.clone()),
    });
    std::fs::write(
        state_dir.join("policy.json"),
        serde_json::to_string_pretty(&payload).unwrap(),
    )
    .unwrap();
}

#[test]
fn fight_retention_prunes_expired_inactive_records_and_unblocks_capacity() {
    let state = tempfile::tempdir().unwrap();
    let old_ts = (chrono::Utc::now()
        - chrono::Duration::seconds(super::policy::FIGHT_START_RETENTION_SECS + 60))
    .to_rfc3339();
    let mut records = serde_json::Map::new();
    for i in 0..512 {
        records.insert(
            format!("grant-old-{i}:run-{i}"),
            serde_json::json!({
                "state": "committed",
                "command_ids": [format!("cmd-old-{i}")],
                "grant_id": format!("grant-old-{i}"),
                "updated_at": old_ts,
            }),
        );
    }
    write_persisted_fight_records(state.path(), &records);

    let policy = Arc::new(PolicyStore::load(state.path(), true));
    assert_eq!(policy.fight_start_run_count(), 512);

    // Issue a fresh active grant and verify auto-pruning at capacity unblocks the new run.
    let grant = issue_fight_grant(&policy, 1);
    policy.record_sanity_checkpoint(
        "cp-unblock",
        FIGHT_PLAN_ID,
        FIGHT_PLAN_HASH,
        30,
        "ai",
        FIGHT_EPOCH,
    );
    let exec = Arc::new(DeviceWriteExecutor::new(policy.clone()));
    let ctl = Arc::new(MockController::new(Vec::new()));
    let session = Arc::new(SurfaceSession::from_controller("mock", None, ctl.clone()));
    let artifacts = Arc::new(ArtifactStore::new(&state.path().join("artifacts")));
    let surface = Arc::new(RecordingSurface {
        cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        inner: session,
        artifacts,
        policy: policy.clone(),
        executor: exec,
        run_id: "fight-fresh-after-cap".into(),
        task_id: 1,
        task_type: "FightStart".into(),
        actor: "ai".into(),
        actor_kind: "ai".into(),
        lease_holder: "ai".into(),
        lease_epoch: FIGHT_EPOCH,
        run_barrier: 1,
        action_seq: std::sync::atomic::AtomicU64::new(0),
        task_params: serde_json::json!({
            "plan_id": FIGHT_PLAN_ID,
            "plan_hash": FIGHT_PLAN_HASH,
            "stage": "1-7",
            "sanity_cost": 6,
            "sanity_floor": 20,
            "checkpoint_run_id": "cp-unblock",
        }),
    });
    let r = run_fight(
        &surface,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(r.status, InputDispatchStatus::Accepted);
    assert_eq!(ctl.clicks().len(), 1);
    assert_eq!(policy.fight_start_run_count(), 1);
    assert_eq!(
        policy.fight_start_state(&grant.id, "fight-fresh-after-cap"),
        Some("committed")
    );
}

#[test]
fn fight_retention_protects_active_grant_records_even_past_ttl() {
    let env = FightEnv::new(2);
    env.policy.revoke(&env.grant.id, "human").unwrap();
    let session_grant = issue_session_fight_grant(&env.policy, 2);
    env.record_checkpoint("cp-active-1", 30);
    let s = env.surface("fight-active-1", 1, 0, "cp-active-1");
    let r = run_fight(&s, FightStartPhase::Start, Some(30), DispatchMode::Accepted);
    assert_eq!(r.status, InputDispatchStatus::Accepted);

    let far_future = chrono::Utc::now()
        + chrono::Duration::seconds(super::policy::FIGHT_START_RETENTION_SECS * 10);
    let pruned = env
        .policy
        .prune_expired_fight_start_runs_at(far_future)
        .unwrap();
    assert_eq!(pruned, 0);
    assert_eq!(
        env.policy
            .fight_start_state(&session_grant.id, "fight-active-1"),
        Some("committed")
    );
}

#[test]
fn fight_retention_protects_pending_in_flight_reservation() {
    let env = FightEnv::new(1);
    env.record_checkpoint("cp-pending-prune", 30);
    let run = "fight-pending-prune";
    let surface = env.surface(run, 1, 0, "cp-pending-prune");
    let auth = WriteAuthorization::FightStart {
        phase: FightStartPhase::Start,
        sanity_current: Some(30),
    };
    let session = surface.inner.clone();
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let join = std::thread::spawn(move || {
        surface.execute_input(
            "fight:start",
            DeviceWriteAction::Tap { x: 110.0, y: 110.0 },
            Some(&auth),
            move |_| {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                session.dispatch_tap(110.0, 110.0)
            },
        )
    });
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    // Even if the grant is revoked mid-flight AND we prune at far_future, the in-flight
    // reservation must remain protected until commit/rollback finishes.
    env.policy.revoke(&env.grant.id, "human").unwrap();
    let far_future = chrono::Utc::now()
        + chrono::Duration::seconds(super::policy::FIGHT_START_RETENTION_SECS * 5);
    let pruned = env
        .policy
        .prune_expired_fight_start_runs_at(far_future)
        .unwrap();
    assert_eq!(pruned, 0);
    assert_eq!(
        env.policy.fight_start_state(&env.grant.id, run),
        Some("reserved")
    );

    release_tx.send(()).unwrap();
    let outcome = join.join().unwrap();
    assert_eq!(outcome.status, InputDispatchStatus::Accepted);
    assert_eq!(
        env.policy.fight_start_state(&env.grant.id, run),
        Some("committed")
    );
}

#[test]
fn fight_retention_accepted_never_reconsumes_before_or_after_prune() {
    let env = FightEnv::new(2);
    env.policy.revoke(&env.grant.id, "human").unwrap();
    let session_grant = issue_session_fight_grant(&env.policy, 2);
    env.record_checkpoint("cp-acc-1", 30);
    let s1 = env.surface("fight-acc", 1, 0, "cp-acc-1");
    assert_eq!(
        run_fight(
            &s1,
            FightStartPhase::Start,
            Some(30),
            DispatchMode::Accepted
        )
        .status,
        InputDispatchStatus::Accepted
    );
    assert_eq!(fight_grant_used(&env.policy, &session_grant.id), 1);

    let far_future = chrono::Utc::now()
        + chrono::Duration::seconds(super::policy::FIGHT_START_RETENTION_SECS * 2);
    assert_eq!(
        env.policy
            .prune_expired_fight_start_runs_at(far_future)
            .unwrap(),
        0
    );
    env.record_checkpoint("cp-acc-2", 30);
    let s2 = env.surface("fight-acc", 2, 0, "cp-acc-2");
    let denied = run_fight(
        &s2,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(denied.status, InputDispatchStatus::PermissionDenied);
    assert!(denied
        .detail
        .as_deref()
        .is_some_and(|d| d.contains("fight_run_already_started")));
    assert_eq!(env.controller.clicks().len(), 1);
    assert_eq!(fight_grant_used(&env.policy, &session_grant.id), 1);

    env.policy.revoke(&session_grant.id, "human").unwrap();
    assert_eq!(
        env.policy
            .prune_expired_fight_start_runs_at(far_future)
            .unwrap(),
        1
    );
    env.record_checkpoint("cp-acc-3", 30);
    let s3 = env.surface("fight-acc", 3, 0, "cp-acc-3");
    let denied2 = run_fight(
        &s3,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(denied2.status, InputDispatchStatus::PermissionDenied);
    // After revoke + prune, the denial reason shifts from `fight_run_already_started`
    // (active grant lock) to `policy_approval_required` (revoked grant).
    assert_eq!(
        last_audit_reason(&env.policy, "fight:start"),
        "policy_approval_required"
    );
    assert_eq!(env.controller.clicks().len(), 1);
}

#[test]
fn fight_retention_unknown_never_retries_and_stays_locked_while_active_or_within_ttl() {
    let env = FightEnv::new(2);
    env.policy.revoke(&env.grant.id, "human").unwrap();
    let session_grant = issue_session_fight_grant(&env.policy, 2);
    env.record_checkpoint("cp-unk-1", 30);
    let s1 = env.surface("fight-unk", 1, 0, "cp-unk-1");
    assert_eq!(
        run_fight(&s1, FightStartPhase::Start, Some(30), DispatchMode::Unknown).status,
        InputDispatchStatus::Unknown
    );
    assert_eq!(
        env.policy.fight_start_state(&session_grant.id, "fight-unk"),
        Some("unknown_committed")
    );
    assert_eq!(fight_grant_used(&env.policy, &session_grant.id), 1);

    let far_future = chrono::Utc::now()
        + chrono::Duration::seconds(super::policy::FIGHT_START_RETENTION_SECS * 2);
    assert_eq!(
        env.policy
            .prune_expired_fight_start_runs_at(far_future)
            .unwrap(),
        0
    );
    env.record_checkpoint("cp-unk-2", 30);
    let s2 = env.surface("fight-unk", 2, 0, "cp-unk-2");
    let denied = run_fight(
        &s2,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(denied.status, InputDispatchStatus::PermissionDenied);
    assert!(denied
        .detail
        .as_deref()
        .is_some_and(|d| d.contains("fight_run_already_started")));
    assert_eq!(env.controller.clicks().len(), 0);

    env.policy.revoke(&session_grant.id, "human").unwrap();
    let within_ttl = chrono::Utc::now()
        + chrono::Duration::seconds(super::policy::FIGHT_START_RETENTION_SECS - 10);
    assert_eq!(
        env.policy
            .prune_expired_fight_start_runs_at(within_ttl)
            .unwrap(),
        0
    );
    assert_eq!(
        env.policy.fight_start_state(&session_grant.id, "fight-unk"),
        Some("unknown_committed")
    );
}

#[test]
fn fight_retention_pruning_never_restores_consumed_grant_budget() {
    let env = FightEnv::new(1);
    env.record_checkpoint("cp-bud-1", 30);
    let s1 = env.surface("fight-bud-1", 1, 0, "cp-bud-1");
    assert_eq!(
        run_fight(
            &s1,
            FightStartPhase::Start,
            Some(30),
            DispatchMode::Accepted
        )
        .status,
        InputDispatchStatus::Accepted
    );
    assert_eq!(fight_grant_used(&env.policy, &env.grant.id), 1);

    // Revoke and prune past TTL; grant.used_count must remain 1 and never reset to 0.
    env.policy.revoke(&env.grant.id, "human").unwrap();
    let far_future = chrono::Utc::now()
        + chrono::Duration::seconds(super::policy::FIGHT_START_RETENTION_SECS + 100);
    assert_eq!(
        env.policy
            .prune_expired_fight_start_runs_at(far_future)
            .unwrap(),
        1
    );
    assert_eq!(fight_grant_used(&env.policy, &env.grant.id), 1);
    assert_eq!(env.policy.fight_start_run_count(), 0);
}

#[test]
fn fight_retention_survives_restart_and_preserves_recent_locks() {
    let env = FightEnv::new(1);
    env.record_checkpoint("cp-rst-1", 30);
    let s1 = env.surface("fight-rst-1", 1, 0, "cp-rst-1");
    assert_eq!(
        run_fight(
            &s1,
            FightStartPhase::Start,
            Some(30),
            DispatchMode::Accepted
        )
        .status,
        InputDispatchStatus::Accepted
    );

    // After restart, grant is inactive (bindings are in-memory only), but within 7d retention
    // the lock is preserved; once past 7d retention, it can be pruned cleanly and persisted.
    let reloaded = PolicyStore::load(&env.state_dir, true);
    assert_eq!(
        reloaded.fight_start_state(&env.grant.id, "fight-rst-1"),
        Some("committed")
    );
    assert_eq!(reloaded.prune_expired_fight_start_runs().unwrap(), 0);
    assert_eq!(reloaded.fight_start_run_count(), 1);

    let after_ttl = chrono::Utc::now()
        + chrono::Duration::seconds(super::policy::FIGHT_START_RETENTION_SECS + 5);
    assert_eq!(
        reloaded
            .prune_expired_fight_start_runs_at(after_ttl)
            .unwrap(),
        1
    );
    assert_eq!(reloaded.fight_start_run_count(), 0);
    drop(reloaded);

    // Reload again to confirm pruning persisted cleanly.
    let reloaded2 = PolicyStore::load(&env.state_dir, true);
    assert_eq!(reloaded2.fight_start_run_count(), 0);
    assert_eq!(
        reloaded2.fight_start_state(&env.grant.id, "fight-rst-1"),
        None
    );
}

#[test]
fn fight_retention_interrupted_persist_rolls_back_in_memory_prune() {
    let state = tempfile::tempdir().unwrap();
    let old_ts = (chrono::Utc::now()
        - chrono::Duration::seconds(super::policy::FIGHT_START_RETENTION_SECS + 60))
    .to_rfc3339();
    let mut records = serde_json::Map::new();
    records.insert(
        "grant-int-1:run-int-1".into(),
        serde_json::json!({
            "state": "committed",
            "command_ids": ["cmd-int-1"],
            "grant_id": "grant-int-1",
            "updated_at": old_ts,
        }),
    );
    write_persisted_fight_records(state.path(), &records);

    let policy = PolicyStore::load(state.path(), true);
    assert_eq!(policy.fight_start_run_count(), 1);

    // Simulate an I/O interruption by replacing policy.json with a directory so atomic rename fails.
    std::fs::remove_file(state.path().join("policy.json")).unwrap();
    std::fs::create_dir(state.path().join("policy.json")).unwrap();

    let err = policy.prune_expired_fight_start_runs().unwrap_err();
    assert!(!err.message.is_empty());
    // In-memory state must have rolled back cleanly so memory never loses the record on I/O error.
    assert_eq!(policy.fight_start_run_count(), 1);
    assert_eq!(
        policy.fight_start_state("grant-int-1", "run-int-1"),
        Some("committed")
    );
}

#[test]
fn fight_retention_repeated_prune_is_idempotent() {
    let state = tempfile::tempdir().unwrap();
    let old_ts = (chrono::Utc::now()
        - chrono::Duration::seconds(super::policy::FIGHT_START_RETENTION_SECS + 120))
    .to_rfc3339();
    let mut records = serde_json::Map::new();
    records.insert(
        "grant-idem-1:run-1".into(),
        serde_json::json!({
            "state": "committed",
            "command_ids": ["cmd-1"],
            "grant_id": "grant-idem-1",
            "updated_at": old_ts,
        }),
    );
    write_persisted_fight_records(state.path(), &records);

    let policy = PolicyStore::load(state.path(), true);
    let now = chrono::Utc::now();
    assert_eq!(policy.prune_expired_fight_start_runs_at(now).unwrap(), 1);
    let disk_after_first = std::fs::read_to_string(state.path().join("policy.json")).unwrap();

    // Second and third prunes are no-ops and do not mutate disk.
    assert_eq!(policy.prune_expired_fight_start_runs_at(now).unwrap(), 0);
    assert_eq!(policy.prune_expired_fight_start_runs_at(now).unwrap(), 0);
    let disk_after_second = std::fs::read_to_string(state.path().join("policy.json")).unwrap();
    assert_eq!(disk_after_first, disk_after_second);
}

#[test]
fn fight_retention_time_boundaries_exact_ttl_and_future_timestamp() {
    let state = tempfile::tempdir().unwrap();
    let base = chrono::Utc::now();
    let mut records = serde_json::Map::new();
    records.insert(
        "grant-tb-1:run-1".into(),
        serde_json::json!({
            "state": "committed",
            "command_ids": ["cmd-1"],
            "grant_id": "grant-tb-1",
            "updated_at": base.to_rfc3339(),
        }),
    );
    // Legacy record without updated_at must NEVER be auto-pruned.
    records.insert(
        "grant-legacy-1:run-legacy".into(),
        serde_json::json!({
            "state": "committed",
            "command_ids": ["cmd-legacy"],
        }),
    );
    // Future-timestamped record (clock skew) must NEVER be pruned at base.
    records.insert(
        "grant-future-1:run-future".into(),
        serde_json::json!({
            "state": "committed",
            "command_ids": ["cmd-future"],
            "grant_id": "grant-future-1",
            "updated_at": (base + chrono::Duration::seconds(3600)).to_rfc3339(),
        }),
    );
    write_persisted_fight_records(state.path(), &records);

    let policy = PolicyStore::load(state.path(), true);
    assert_eq!(policy.fight_start_run_count(), 3);

    // 1 second before retention expires -> 0 pruned.
    let just_before =
        base + chrono::Duration::seconds(super::policy::FIGHT_START_RETENTION_SECS - 1);
    assert_eq!(
        policy
            .prune_expired_fight_start_runs_at(just_before)
            .unwrap(),
        0
    );
    assert_eq!(policy.fight_start_run_count(), 3);

    // Exact retention boundary -> only grant-tb-1 is pruned; legacy and future stay protected.
    let exact_boundary =
        base + chrono::Duration::seconds(super::policy::FIGHT_START_RETENTION_SECS);
    assert_eq!(
        policy
            .prune_expired_fight_start_runs_at(exact_boundary)
            .unwrap(),
        1
    );
    assert_eq!(policy.fight_start_state("grant-tb-1", "run-1"), None);
    assert_eq!(
        policy.fight_start_state("grant-legacy-1", "run-legacy"),
        Some("committed")
    );
    assert_eq!(
        policy.fight_start_state("grant-future-1", "run-future"),
        Some("committed")
    );
}

#[test]
fn fight_retention_corrupt_persisted_state_or_bad_timestamp_fails_closed() {
    // 1. Corrupt JSON file -> prune refuses fail-closed.
    let state1 = tempfile::tempdir().unwrap();
    std::fs::write(state1.path().join("policy.json"), b"{ corrupt").unwrap();
    let p1 = PolicyStore::load(state1.path(), true);
    let err1 = p1.prune_expired_fight_start_runs().unwrap_err();
    assert_eq!(
        err1.context
            .get("reason_code")
            .and_then(serde_json::Value::as_str),
        Some("fight_state_untrusted")
    );

    // 2. Valid JSON but invalid RFC3339 updated_at -> load marks fight_start_state_untrusted.
    let state2 = tempfile::tempdir().unwrap();
    let mut records = serde_json::Map::new();
    records.insert(
        "grant-badts:run-1".into(),
        serde_json::json!({
            "state": "committed",
            "command_ids": ["cmd-1"],
            "grant_id": "grant-badts",
            "updated_at": "not-a-timestamp",
        }),
    );
    write_persisted_fight_records(state2.path(), &records);
    let p2 = PolicyStore::load(state2.path(), true);
    let err2 = p2.prune_expired_fight_start_runs().unwrap_err();
    assert_eq!(
        err2.context
            .get("reason_code")
            .and_then(serde_json::Value::as_str),
        Some("fight_state_untrusted")
    );
}

#[test]
fn fight_retention_concurrent_prune_and_execution_is_safe() {
    let state = tempfile::tempdir().unwrap();
    let old_ts = (chrono::Utc::now()
        - chrono::Duration::seconds(super::policy::FIGHT_START_RETENTION_SECS + 60))
    .to_rfc3339();
    let mut records = serde_json::Map::new();
    for i in 0..512 {
        records.insert(
            format!("grant-conc-old-{i}:run-{i}"),
            serde_json::json!({
                "state": "committed",
                "command_ids": [format!("cmd-old-{i}")],
                "grant_id": format!("grant-conc-old-{i}"),
                "updated_at": old_ts,
            }),
        );
    }
    write_persisted_fight_records(state.path(), &records);

    let policy = Arc::new(PolicyStore::load(state.path(), true));
    let grant = issue_fight_grant(&policy, 2);
    policy.record_sanity_checkpoint(
        "cp-conc-1",
        FIGHT_PLAN_ID,
        FIGHT_PLAN_HASH,
        30,
        "ai",
        FIGHT_EPOCH,
    );
    policy.record_sanity_checkpoint(
        "cp-conc-2",
        FIGHT_PLAN_ID,
        FIGHT_PLAN_HASH,
        30,
        "ai",
        FIGHT_EPOCH,
    );

    let barrier = Arc::new(std::sync::Barrier::new(3));
    let p_prune = policy.clone();
    let b_prune = barrier.clone();
    let t_prune = std::thread::spawn(move || {
        b_prune.wait();
        p_prune.prune_expired_fight_start_runs().unwrap()
    });

    let p_a = policy.clone();
    let b_a = barrier.clone();
    let ctl_a = Arc::new(MockController::new(Vec::new()));
    let ctl_a_ref = ctl_a.clone();
    let dir_a = state.path().join("art-a");
    let t_a = std::thread::spawn(move || {
        let exec = Arc::new(DeviceWriteExecutor::new(p_a.clone()));
        let session = Arc::new(SurfaceSession::from_controller("mock", None, ctl_a_ref));
        let surface = Arc::new(RecordingSurface {
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            inner: session,
            artifacts: Arc::new(ArtifactStore::new(&dir_a)),
            policy: p_a,
            executor: exec,
            run_id: "fight-conc-a".into(),
            task_id: 1,
            task_type: "FightStart".into(),
            actor: "ai".into(),
            actor_kind: "ai".into(),
            lease_holder: "ai".into(),
            lease_epoch: FIGHT_EPOCH,
            run_barrier: 1,
            action_seq: std::sync::atomic::AtomicU64::new(0),
            task_params: serde_json::json!({
                "plan_id": FIGHT_PLAN_ID,
                "plan_hash": FIGHT_PLAN_HASH,
                "stage": "1-7",
                "sanity_cost": 6,
                "sanity_floor": 20,
                "checkpoint_run_id": "cp-conc-1",
            }),
        });
        b_a.wait();
        run_fight(
            &surface,
            FightStartPhase::Start,
            Some(30),
            DispatchMode::Accepted,
        )
    });

    let p_b = policy.clone();
    let b_b = barrier.clone();
    let ctl_b = Arc::new(MockController::new(Vec::new()));
    let ctl_b_ref = ctl_b.clone();
    let dir_b = state.path().join("art-b");
    let t_b = std::thread::spawn(move || {
        let exec = Arc::new(DeviceWriteExecutor::new(p_b.clone()));
        let session = Arc::new(SurfaceSession::from_controller("mock", None, ctl_b_ref));
        let surface = Arc::new(RecordingSurface {
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            inner: session,
            artifacts: Arc::new(ArtifactStore::new(&dir_b)),
            policy: p_b,
            executor: exec,
            run_id: "fight-conc-b".into(),
            task_id: 2,
            task_type: "FightStart".into(),
            actor: "ai".into(),
            actor_kind: "ai".into(),
            lease_holder: "ai".into(),
            lease_epoch: FIGHT_EPOCH,
            run_barrier: 1,
            action_seq: std::sync::atomic::AtomicU64::new(0),
            task_params: serde_json::json!({
                "plan_id": FIGHT_PLAN_ID,
                "plan_hash": FIGHT_PLAN_HASH,
                "stage": "1-7",
                "sanity_cost": 6,
                "sanity_floor": 20,
                "checkpoint_run_id": "cp-conc-2",
            }),
        });
        b_b.wait();
        run_fight(
            &surface,
            FightStartPhase::Start,
            Some(30),
            DispatchMode::Accepted,
        )
    });

    let pruned = t_prune.join().unwrap();
    let ra = t_a.join().unwrap();
    let rb = t_b.join().unwrap();
    // Under `Barrier::new(3)`, either `t_prune` acquires the lock first (`pruned == 512`)
    // or `t_a`/`t_b` enters `reserve_at` first and auto-prunes all 512 expired records inline
    // (`pruned == 0`).
    assert!(
        pruned == 512 || pruned == 0,
        "expected atomic prune of either all 512 expired records or 0 when inline reserve auto-pruned first, got {pruned}"
    );
    for i in 0..512 {
        assert_eq!(
            policy.fight_start_state(&format!("grant-conc-old-{i}"), &format!("run-{i}")),
            None
        );
    }
    assert_eq!(ra.status, InputDispatchStatus::Accepted);
    assert_eq!(rb.status, InputDispatchStatus::Accepted);
    assert_eq!(ctl_a.clicks().len(), 1);
    assert_eq!(ctl_b.clicks().len(), 1);
    assert_eq!(fight_grant_used(&policy, &grant.id), 2);
    assert_eq!(policy.fight_start_run_count(), 2);
    assert_eq!(
        policy.fight_start_state(&grant.id, "fight-conc-a"),
        Some("committed")
    );
    assert_eq!(
        policy.fight_start_state(&grant.id, "fight-conc-b"),
        Some("committed")
    );
}

// ============================================================================
// Step 3: Canonical Collision-Safe `run_lock_key` & Legacy Migration Tests
// ============================================================================

fn make_fight_surface_for(
    policy: &Arc<PolicyStore>,
    art_dir: &std::path::Path,
    run_id: &str,
    checkpoint_id: &str,
    task_id: i32,
) -> (Arc<RecordingSurface>, Arc<MockController>) {
    let ctl = Arc::new(MockController::new(Vec::new()));
    let exec = Arc::new(DeviceWriteExecutor::new(policy.clone()));
    let session = Arc::new(SurfaceSession::from_controller("mock", None, ctl.clone()));
    let surface = Arc::new(RecordingSurface {
        cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        inner: session,
        artifacts: Arc::new(ArtifactStore::new(art_dir)),
        policy: policy.clone(),
        executor: exec,
        run_id: run_id.into(),
        task_id,
        task_type: "FightStart".into(),
        actor: "ai".into(),
        actor_kind: "ai".into(),
        lease_holder: "ai".into(),
        lease_epoch: FIGHT_EPOCH,
        run_barrier: 1,
        action_seq: std::sync::atomic::AtomicU64::new(0),
        task_params: serde_json::json!({
            "plan_id": FIGHT_PLAN_ID,
            "plan_hash": FIGHT_PLAN_HASH,
            "stage": "1-7",
            "sanity_cost": 6,
            "sanity_floor": 20,
            "checkpoint_run_id": checkpoint_id,
        }),
    });
    (surface, ctl)
}

#[test]
fn lock_key_delimiter_injection_never_collides() {
    use crate::policy::{decode_run_lock_key, encode_run_lock_key};

    let pairs = [
        (("a:b", "c"), ("a", "b:c")),
        (("a|1:b", "c"), ("a", "1:b|c")),
        (("g1:2:r1", "x"), ("g1", "2:r1:x")),
        (("v1:1:a", "b"), ("v1", "1:a|1:b")),
        (("g:1|2:r", "k:v"), ("g:1", "2:r|k:v")),
    ];
    for ((g1, r1), (g2, r2)) in pairs {
        let k1 = encode_run_lock_key(g1, r1).unwrap();
        let k2 = encode_run_lock_key(g2, r2).unwrap();
        assert_ne!(
            k1, k2,
            "delimiter injection collided: ({g1},{r1}) vs ({g2},{r2})"
        );
        assert_eq!(decode_run_lock_key(&k1), Some((g1, r1)));
        assert_eq!(decode_run_lock_key(&k2), Some((g2, r2)));
    }
}

#[test]
fn lock_key_empty_and_whitespace_fields_fail_closed() {
    use crate::policy::encode_run_lock_key;

    for (g, r) in [
        ("", "run-1"),
        ("   ", "run-1"),
        ("\t\n", "run-1"),
        ("grant-1", ""),
        ("grant-1", "   "),
        ("", ""),
    ] {
        assert!(
            encode_run_lock_key(g, r).is_err(),
            "empty/whitespace field must be rejected: ({g:?}, {r:?})"
        );
    }

    // End-to-end: empty/whitespace run_id fails closed with zero device writes.
    let state = tempfile::tempdir().unwrap();
    let policy = Arc::new(PolicyStore::load(state.path(), true));
    let _grant = issue_fight_grant(&policy, 1);
    policy.record_sanity_checkpoint(
        "cp-empty",
        FIGHT_PLAN_ID,
        FIGHT_PLAN_HASH,
        30,
        "ai",
        FIGHT_EPOCH,
    );
    let (surface, ctl) =
        make_fight_surface_for(&policy, &state.path().join("art"), "   ", "cp-empty", 1);
    let r = run_fight(
        &surface,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(r.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(ctl.clicks().len(), 0);
}

#[test]
fn lock_key_unicode_roundtrip_and_distinctness() {
    use crate::policy::{decode_run_lock_key, encode_run_lock_key};

    let cases = [
        ("授权:主线", "任务|1-7🚀"),
        ("授权", "主线:任务|1-7🚀"),
        ("café", "naïve\u{200b}run"),
        ("日本語:キー", "한국어|실행"),
    ];
    let mut keys = std::collections::BTreeSet::new();
    for (g, r) in cases {
        let k = encode_run_lock_key(g, r).unwrap();
        assert_eq!(decode_run_lock_key(&k), Some((g, r)));
        assert!(keys.insert(k), "duplicate unicode lock key for ({g}, {r})");
    }

    // End-to-end persistence round-trip with Unicode + delimiter run_id.
    let state = tempfile::tempdir().unwrap();
    let policy = Arc::new(PolicyStore::load(state.path(), true));
    let grant = issue_fight_grant(&policy, 1);
    let unicode_run = "作战:1-7|🚀";
    policy.record_sanity_checkpoint(
        "cp-uni",
        FIGHT_PLAN_ID,
        FIGHT_PLAN_HASH,
        30,
        "ai",
        FIGHT_EPOCH,
    );
    let (surface, ctl) =
        make_fight_surface_for(&policy, &state.path().join("art"), unicode_run, "cp-uni", 1);
    let r = run_fight(
        &surface,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(r.status, InputDispatchStatus::Accepted);
    assert_eq!(ctl.clicks().len(), 1);
    assert_eq!(
        policy.fight_start_state(&grant.id, unicode_run),
        Some("committed")
    );

    let reloaded = PolicyStore::load(state.path(), true);
    assert_eq!(
        reloaded.fight_start_state(&grant.id, unicode_run),
        Some("committed")
    );
}

#[test]
fn lock_key_overlong_fields_are_rejected_and_fail_closed() {
    use crate::policy::{decode_run_lock_key, encode_run_lock_key, MAX_LOCK_KEY_FIELD_BYTES};

    let exact = "a".repeat(MAX_LOCK_KEY_FIELD_BYTES);
    let too_long = "a".repeat(MAX_LOCK_KEY_FIELD_BYTES + 1);
    let k_ok = encode_run_lock_key(&exact, &exact).unwrap();
    assert_eq!(
        decode_run_lock_key(&k_ok),
        Some((exact.as_str(), exact.as_str()))
    );
    assert_eq!(
        encode_run_lock_key(&too_long, "r1"),
        Err("grant_id_too_long")
    );
    assert_eq!(encode_run_lock_key("g1", &too_long), Err("run_id_too_long"));

    // Multi-byte UTF-8 exceeding byte limit even though char count < 256.
    let utf8_too_long = "界".repeat(MAX_LOCK_KEY_FIELD_BYTES / 3 + 1);
    assert!(utf8_too_long.len() > MAX_LOCK_KEY_FIELD_BYTES);
    assert_eq!(
        encode_run_lock_key("g1", &utf8_too_long),
        Err("run_id_too_long")
    );

    // End-to-end: overlong run_id is denied with zero clicks on FightStart.
    let state = tempfile::tempdir().unwrap();
    let policy = Arc::new(PolicyStore::load(state.path(), true));
    let _grant = issue_fight_grant(&policy, 1);
    policy.record_sanity_checkpoint(
        "cp-long",
        FIGHT_PLAN_ID,
        FIGHT_PLAN_HASH,
        30,
        "ai",
        FIGHT_EPOCH,
    );
    let (surface, ctl) =
        make_fight_surface_for(&policy, &state.path().join("art"), &too_long, "cp-long", 1);
    let r = run_fight(
        &surface,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(r.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(ctl.clicks().len(), 0);
}

#[test]
fn lock_key_prefix_relationships_never_collide() {
    use crate::policy::encode_run_lock_key;

    let pairs = [
        (("g", "12"), ("g1", "2")),
        (("grant", "run1"), ("grant_run", "1")),
        (("ab", "cd"), ("abc", "d")),
        (("10", "1"), ("1", "01")),
    ];
    for ((g1, r1), (g2, r2)) in pairs {
        assert_ne!(
            encode_run_lock_key(g1, r1).unwrap(),
            encode_run_lock_key(g2, r2).unwrap()
        );
    }
}

#[test]
fn lock_key_field_swap_never_collides() {
    use crate::policy::encode_run_lock_key;

    for (a, b) in [("alpha", "beta"), ("1234", "5678"), ("grant-x", "run-y")] {
        let k1 = encode_run_lock_key(a, b).unwrap();
        let k2 = encode_run_lock_key(b, a).unwrap();
        assert_ne!(k1, k2);
    }
}

#[test]
fn lock_key_duplicate_requests_hit_same_lock_and_block_replay() {
    let state = tempfile::tempdir().unwrap();
    let policy = Arc::new(PolicyStore::load(state.path(), true));
    let grant = issue_fight_grant(&policy, 2);
    let special_run = "run:dup|v1:1:x";
    policy.record_sanity_checkpoint(
        "cp-dup-1",
        FIGHT_PLAN_ID,
        FIGHT_PLAN_HASH,
        30,
        "ai",
        FIGHT_EPOCH,
    );
    let (s1, ctl1) = make_fight_surface_for(
        &policy,
        &state.path().join("a1"),
        special_run,
        "cp-dup-1",
        1,
    );
    let r1 = run_fight(
        &s1,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(r1.status, InputDispatchStatus::Accepted);
    assert_eq!(ctl1.clicks().len(), 1);

    // Same (grant_id, special_run) with a new checkpoint & new task_id must hit the exact same lock.
    policy.record_sanity_checkpoint(
        "cp-dup-2",
        FIGHT_PLAN_ID,
        FIGHT_PLAN_HASH,
        30,
        "ai",
        FIGHT_EPOCH,
    );
    let (s2, ctl2) = make_fight_surface_for(
        &policy,
        &state.path().join("a2"),
        special_run,
        "cp-dup-2",
        2,
    );
    let r2 = run_fight(
        &s2,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(r2.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(
        last_audit_reason(&policy, "fight:start"),
        "fight_run_already_started"
    );
    assert_eq!(ctl2.clicks().len(), 0);
    assert_eq!(fight_grant_used(&policy, &grant.id), 1);
}

#[test]
fn lock_key_is_cross_process_deterministic_golden_vectors() {
    use crate::policy::{decode_run_lock_key, encode_run_lock_key};

    // Fixed golden vectors guarantee byte-identical keys across processes, platforms, and runs.
    let vectors = [
        ("g1", "r1", "v1:2:g1|2:r1"),
        ("a:b", "c", "v1:3:a:b|1:c"),
        ("a", "b:c", "v1:1:a|3:b:c"),
        ("授权", "🚀", "v1:6:授权|4:🚀"),
    ];
    for (g, r, expected) in vectors {
        let actual = encode_run_lock_key(g, r).unwrap();
        assert_eq!(actual, expected);
        assert_eq!(decode_run_lock_key(&actual), Some((g, r)));
    }
}

#[test]
fn lock_key_persisted_recovery_and_fail_closed_legacy_migration() {
    let fixed_now = chrono::DateTime::parse_from_rfc3339("2026-12-26T12:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let now_ts = fixed_now.to_rfc3339();
    let day = fixed_now.format("%Y-%-m-%-d").to_string();

    // 1. Unambiguous single-colon legacy keys migrate cleanly to v1 and preserve locks.
    let dir_ok = tempfile::tempdir().unwrap();
    let legacy_ok = serde_json::json!({
        "persist_revision": 1,
        "grants": [],
        "daily_ledger": {
            "day": day,
            "mall_credit_spent": 40,
            "mall_credit_runs": { "g-mall:r-mall": 40 },
            "mall_run_states": {
                "g-mall:r-mall": { "state": "committed", "command_id": "cmd-1", "cost": 40 }
            }
        },
        "fight_start_runs": {
            "g-fight:r-fight": {
                "state": "committed",
                "command_ids": ["f-cmd-1"],
                "grant_id": "g-fight",
                "updated_at": now_ts
            }
        }
    });
    std::fs::write(dir_ok.path().join("policy.json"), legacy_ok.to_string()).unwrap();
    let p_ok = PolicyStore::load(dir_ok.path(), true);
    assert_eq!(
        p_ok.fight_start_state("g-fight", "r-fight"),
        Some("committed")
    );
    assert_eq!(p_ok.mall_run_state("g-mall", "r-mall"), Some("committed"));

    // 2. Ambiguous multi-colon legacy key in fight_start_runs fails closed (never silently guessed/dropped).
    let dir_ambig_fight = tempfile::tempdir().unwrap();
    let ambig_fight = serde_json::json!({
        "persist_revision": 1,
        "grants": [],
        "fight_start_runs": {
            "a:b:c": { "state": "committed", "command_ids": ["c1"], "updated_at": now_ts }
        }
    });
    std::fs::write(
        dir_ambig_fight.path().join("policy.json"),
        ambig_fight.to_string(),
    )
    .unwrap();
    let p_af = Arc::new(PolicyStore::load(dir_ambig_fight.path(), true));
    let _g = issue_fight_grant(&p_af, 1);
    p_af.record_sanity_checkpoint(
        "cp-af",
        FIGHT_PLAN_ID,
        FIGHT_PLAN_HASH,
        30,
        "ai",
        FIGHT_EPOCH,
    );
    let (s_af, ctl_af) = make_fight_surface_for(
        &p_af,
        &dir_ambig_fight.path().join("art"),
        "r-new",
        "cp-af",
        1,
    );
    let r_af = run_fight(
        &s_af,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(r_af.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(
        last_audit_reason(&p_af, "fight:start"),
        "fight_state_untrusted"
    );
    assert_eq!(ctl_af.clicks().len(), 0);

    // 3. Duplicate legacy + canonical v1 mapping to same logical key fails closed.
    let dir_dup = tempfile::tempdir().unwrap();
    let dup_json = serde_json::json!({
        "persist_revision": 1,
        "grants": [],
        "fight_start_runs": {
            "g1:r1": { "state": "committed", "command_ids": ["c1"], "updated_at": now_ts },
            "v1:2:g1|2:r1": { "state": "committed", "command_ids": ["c2"], "updated_at": now_ts }
        }
    });
    std::fs::write(dir_dup.path().join("policy.json"), dup_json.to_string()).unwrap();
    let p_dup = PolicyStore::load(dir_dup.path(), true);
    let err_dup = p_dup.prune_expired_fight_start_runs().unwrap_err();
    assert_eq!(
        err_dup
            .context
            .get("reason_code")
            .and_then(serde_json::Value::as_str),
        Some("fight_state_untrusted")
    );

    // 4. Mismatched record.grant_id vs key grant_id fails closed.
    let dir_mismatch = tempfile::tempdir().unwrap();
    let mismatch_json = serde_json::json!({
        "persist_revision": 1,
        "grants": [],
        "fight_start_runs": {
            "v1:2:g1|2:r1": {
                "state": "committed",
                "command_ids": ["c1"],
                "grant_id": "g-other",
                "updated_at": now_ts
            }
        }
    });
    std::fs::write(
        dir_mismatch.path().join("policy.json"),
        mismatch_json.to_string(),
    )
    .unwrap();
    let p_mm = PolicyStore::load(dir_mismatch.path(), true);
    let err_mm = p_mm.prune_expired_fight_start_runs().unwrap_err();
    assert_eq!(
        err_mm
            .context
            .get("reason_code")
            .and_then(serde_json::Value::as_str),
        Some("fight_state_untrusted")
    );

    // 5. Ambiguous multi-colon legacy key in daily_ledger fails closed for Mall purchases.
    let dir_ambig_mall = tempfile::tempdir().unwrap();
    let ambig_mall = serde_json::json!({
        "persist_revision": 1,
        "grants": [],
        "daily_ledger": {
            "day": day,
            "mall_credit_spent": 40,
            "mall_run_states": {
                "g:x:r": { "state": "committed", "command_id": "c1", "cost": 40 }
            }
        }
    });
    std::fs::write(
        dir_ambig_mall.path().join("policy.json"),
        ambig_mall.to_string(),
    )
    .unwrap();
    let p_am = Arc::new(PolicyStore::load(dir_ambig_mall.path(), true));
    let _mg = issue_mall_grant(&p_am, "human", "human", 2);
    let (dec, token) = p_am
        .reserve_at(
            &mall_request("human", "run-new", "cmd-new", 20.0),
            None,
            fixed_now,
        )
        .unwrap();
    assert!(!dec.allowed);
    assert!(token.is_none());
    assert_eq!(dec.reason_code, "mall_state_untrusted");
}

#[test]
fn lock_key_concurrent_requests_with_special_ids_are_isolated_and_safe() {
    let state = tempfile::tempdir().unwrap();
    let policy = Arc::new(PolicyStore::load(state.path(), true));
    let grant = issue_fight_grant(&policy, 2);
    policy.record_sanity_checkpoint(
        "cp-k-1",
        FIGHT_PLAN_ID,
        FIGHT_PLAN_HASH,
        30,
        "ai",
        FIGHT_EPOCH,
    );
    policy.record_sanity_checkpoint(
        "cp-k-2",
        FIGHT_PLAN_ID,
        FIGHT_PLAN_HASH,
        30,
        "ai",
        FIGHT_EPOCH,
    );
    policy.record_sanity_checkpoint(
        "cp-k-3",
        FIGHT_PLAN_ID,
        FIGHT_PLAN_HASH,
        30,
        "ai",
        FIGHT_EPOCH,
    );

    let barrier = Arc::new(std::sync::Barrier::new(3));
    let spawn_fight =
        |run_id: &'static str, cp_id: &'static str, task_id: i32, sub: &'static str| {
            let p = policy.clone();
            let b = barrier.clone();
            let dir = state.path().join(sub);
            let (surface, ctl) = make_fight_surface_for(&p, &dir, run_id, cp_id, task_id);
            let handle = std::thread::spawn(move || {
                b.wait();
                run_fight(
                    &surface,
                    FightStartPhase::Start,
                    Some(30),
                    DispatchMode::Accepted,
                )
            });
            (handle, ctl)
        };

    // Two threads race on the SAME special run_id ("run:1|a"), while a third uses a distinct
    // special run_id ("run:1|b") that would be risky under naive delimiter parsing.
    let (h1, c1) = spawn_fight("run:1|a", "cp-k-1", 1, "k1");
    let (h2, c2) = spawn_fight("run:1|a", "cp-k-2", 2, "k2");
    let (h3, c3) = spawn_fight("run:1|b", "cp-k-3", 3, "k3");

    let r1 = h1.join().unwrap();
    let r2 = h2.join().unwrap();
    let r3 = h3.join().unwrap();

    // Exactly one of (h1, h2) wins "run:1|a"; h3 wins "run:1|b".
    let a_accepted = usize::from(r1.status == InputDispatchStatus::Accepted)
        + usize::from(r2.status == InputDispatchStatus::Accepted);
    assert_eq!(a_accepted, 1, "r1={:?} r2={:?}", r1.status, r2.status);
    assert_eq!(r3.status, InputDispatchStatus::Accepted);
    assert_eq!(c1.clicks().len() + c2.clicks().len(), 1);
    assert_eq!(c3.clicks().len(), 1);
    assert_eq!(fight_grant_used(&policy, &grant.id), 2);
    assert_eq!(
        policy.fight_start_state(&grant.id, "run:1|a"),
        Some("committed")
    );
    assert_eq!(
        policy.fight_start_state(&grant.id, "run:1|b"),
        Some("committed")
    );
}

// ============================================================================
// Adversarial Blind-Spot Hardening Tests (W2 / F-P2-096)
// ============================================================================

#[test]
fn fight_capacity_exhausted_without_prunable_records_fails_closed() {
    let state = tempfile::tempdir().unwrap();
    let recent_ts = chrono::Utc::now().to_rfc3339();
    let mut records = serde_json::Map::new();
    for i in 0..512 {
        records.insert(
            format!("grant-recent-{i}:run-{i}"),
            serde_json::json!({
                "state": "committed",
                "command_ids": [format!("cmd-recent-{i}")],
                "grant_id": format!("grant-recent-{i}"),
                "updated_at": recent_ts,
            }),
        );
    }
    write_persisted_fight_records(state.path(), &records);

    let policy = Arc::new(PolicyStore::load(state.path(), true));
    assert_eq!(policy.fight_start_run_count(), 512);
    let _grant = issue_fight_grant(&policy, 1);
    policy.record_sanity_checkpoint(
        "cp-cap-full",
        FIGHT_PLAN_ID,
        FIGHT_PLAN_HASH,
        30,
        "ai",
        FIGHT_EPOCH,
    );
    let (surface, ctl) = make_fight_surface_for(
        &policy,
        &state.path().join("art-cap-full"),
        "fight-over-cap",
        "cp-cap-full",
        1,
    );
    let r = run_fight(
        &surface,
        FightStartPhase::Start,
        Some(30),
        DispatchMode::Accepted,
    );
    assert_eq!(r.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(
        last_audit_reason(&policy, "fight:start"),
        "fight_state_capacity_exhausted"
    );
    assert_eq!(ctl.clicks().len(), 0);
    assert_eq!(policy.fight_start_run_count(), 512);
}

#[test]
fn fight_tampered_plan_or_floor_in_task_params_denied_zero_click() {
    let cases = [
        (
            "plan_id",
            serde_json::json!("plan-evil"),
            "fight_plan_mismatch",
        ),
        (
            "plan_hash",
            serde_json::json!("hash-evil"),
            "fight_plan_hash_mismatch",
        ),
        (
            "stage",
            serde_json::json!("1-8"),
            "fight_plan_metadata_mismatch",
        ),
        (
            "sanity_floor",
            serde_json::json!(1),
            "fight_plan_metadata_mismatch",
        ),
    ];
    for (field, tampered, expected_code) in cases {
        let env = FightEnv::new(1);
        let cp_id = format!("cp-tamper-{field}");
        env.record_checkpoint(&cp_id, 30);
        let mut params = serde_json::json!({
            "plan_id": FIGHT_PLAN_ID,
            "plan_hash": FIGHT_PLAN_HASH,
            "stage": "1-7",
            "sanity_cost": 6,
            "sanity_floor": 20,
            "checkpoint_run_id": cp_id,
        });
        params[field] = tampered;
        let surface = Arc::new(RecordingSurface {
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            inner: env.session.clone(),
            artifacts: env.artifacts.clone(),
            policy: env.policy.clone(),
            executor: env.executor.clone(),
            run_id: format!("fight-tamper-{field}"),
            task_id: 1,
            task_type: "FightStart".into(),
            actor: "ai".into(),
            actor_kind: "ai".into(),
            lease_holder: "ai".into(),
            lease_epoch: FIGHT_EPOCH,
            run_barrier: env.executor.stop_generation(),
            action_seq: std::sync::atomic::AtomicU64::new(0),
            task_params: params,
        });
        let r = run_fight(
            &surface,
            FightStartPhase::Start,
            Some(30),
            DispatchMode::Accepted,
        );
        assert_eq!(
            r.status,
            InputDispatchStatus::PermissionDenied,
            "field={field}"
        );
        assert_eq!(
            last_audit_reason(&env.policy, "fight:start"),
            expected_code,
            "field={field}"
        );
        assert_eq!(env.controller.clicks().len(), 0, "field={field}");
    }
}

#[test]
fn mall_unwhitelisted_product_or_over_unit_price_denied_zero_click() {
    let env = MallEnv::new();
    let surface = env.surface("mall-adv-prod", 1, 0);
    let bad_product = WriteAuthorization::MallCreditPurchase {
        product: "源石".into(),
        price: 10,
    };
    let s = surface.inner.clone();
    let r1 = surface.execute_input(
        "mall:buy_credit",
        DeviceWriteAction::Tap { x: 120.0, y: 120.0 },
        Some(&bad_product),
        move |_| s.dispatch_tap(120.0, 120.0),
    );
    assert_eq!(r1.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(
        last_audit_reason(&env.policy, "mall:buy_credit"),
        "mall_product_untrusted"
    );
    assert_eq!(env.controller.clicks().len(), 0);

    let surface2 = env.surface("mall-adv-price", 2, 0);
    let r2 = run_mall(&surface2, 51, DispatchMode::Accepted);
    assert_eq!(r2.status, InputDispatchStatus::PermissionDenied);
    assert_eq!(
        last_audit_reason(&env.policy, "mall:buy_credit"),
        "mall_price_untrusted"
    );
    assert_eq!(env.controller.clicks().len(), 0);
    let (_, spent, pending) = env.policy.mall_daily_ledger_snapshot();
    assert_eq!((spent, pending), (0, 0));
}
