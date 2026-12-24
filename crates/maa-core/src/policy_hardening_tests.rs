//! Cross-layer Policy hardening tests: real `RecordingSurface` -> `DeviceWriteExecutor` ->
//! `PolicyStore` reservations/commits/rollbacks, including same-run replay, altered
//! task_id/command_id, concurrency, explicit zero-write rollback and daemon reload.

use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use maa_controller::{
    Controller, InputDispatchResult, InputDispatchStatus, MockController, SurfaceSession,
    WriteAuthorization,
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
        .rev()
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
    let direct = env.policy.reserve(
        &mall_request(&env.holder, run, "task:mall-run-rb:1:1", 30.0),
        None,
    );
    assert!(direct.is_err() || !direct.unwrap().0.allowed);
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
    let over = during.reserve(
        &mall_request("human", "mall-run-new", "cmd-new", 80.0),
        None,
    );
    assert!(over.is_err() || !over.unwrap().0.allowed);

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
    let after_over = after.reserve(
        &mall_request("human", "mall-run-after", "cmd-after", 80.0),
        None,
    );
    assert!(after_over.is_err() || !after_over.unwrap().0.allowed);
}
