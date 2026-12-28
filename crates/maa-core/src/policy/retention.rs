use super::*;

impl PolicyStore {
    /// Record a daemon-verified SanityInspect checkpoint from a completed run. This is a Rust
    /// API used by the core task runner (never exposed over JSON-RPC); Policy still requires
    /// the checkpoint's plan metadata, lease/epoch and freshness to match a human-approved
    /// fight grant and a fresh FightStart OCR reading.
    #[allow(clippy::too_many_arguments)]
    pub fn record_sanity_checkpoint(
        &self,
        run_id: &str,
        plan_id: &str,
        plan_hash: &str,
        current: u32,
        lease_holder: &str,
        epoch: u64,
    ) {
        self.record_sanity_checkpoint_at(
            run_id,
            plan_id,
            plan_hash,
            current,
            lease_holder,
            epoch,
            Utc::now(),
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_sanity_checkpoint_at(
        &self,
        run_id: &str,
        plan_id: &str,
        plan_hash: &str,
        current: u32,
        lease_holder: &str,
        epoch: u64,
        recorded_at: DateTime<Utc>,
    ) {
        if run_id.trim().is_empty()
            || plan_id.trim().is_empty()
            || plan_hash.trim().is_empty()
            || lease_holder.trim().is_empty()
            || epoch == 0
            || current == 0
        {
            return;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // A checkpoint that has already been claimed by an authorized start cannot be
        // re-armed by re-recording the same checkpoint id; a retry after rollback must come
        // from a fresh SanityInspect run with a new checkpoint id.
        let claimed_by = inner
            .checkpoints
            .get(run_id)
            .and_then(|cp| cp.claimed_by.clone());
        if !inner.checkpoints.contains_key(run_id) {
            // Prune against wall-clock now, not the incoming checkpoint's (possibly
            // backdated test/harness) recorded_at; otherwise a stale record would evict
            // currently valid checkpoints for other runs/plans.
            prune_checkpoints(&mut inner, Utc::now());
        }
        inner.checkpoints.insert(
            run_id.to_string(),
            SanityCheckpoint {
                plan_id: plan_id.to_string(),
                plan_hash: plan_hash.to_string(),
                current,
                lease_holder: lease_holder.to_string(),
                epoch,
                recorded_at,
                claimed_by,
            },
        );
    }

    /// Read-only status helper for diagnostics/tests: latest daemon checkpoint for a run.
    pub fn sanity_checkpoint_current(&self, run_id: &str) -> Option<u32> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .checkpoints
            .get(run_id)
            .map(|c| c.current)
    }

    /// Durable daily mall ledger snapshot `(day, spent, pending_total)` for diagnostics/tests.
    pub fn mall_daily_ledger_snapshot(&self) -> (String, u64, u64) {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (
            inner.daily_ledger.day.clone(),
            inner.daily_ledger.mall_credit_spent,
            inner.daily_ledger.mall_pending.values().sum(),
        )
    }

    /// Diagnostic view of a Mall purchase run state (`reserved`/`committed`/
    /// `unknown_committed`/`rolled_back`), keyed by trusted grant id and run id.
    pub fn mall_run_state(&self, grant_id: &str, run_id: &str) -> Option<&'static str> {
        let key = encode_run_lock_key(grant_id, run_id).ok()?;
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .daily_ledger
            .mall_run_states
            .get(&key)
            .map(|r| r.state.as_str())
    }

    /// Diagnostic view of a Fight start run state (`reserved`/`committed`/
    /// `unknown_committed`/`rolled_back`), keyed by trusted grant id and run id.
    pub fn fight_start_state(&self, grant_id: &str, run_id: &str) -> Option<&'static str> {
        let key = encode_run_lock_key(grant_id, run_id).ok()?;
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .fight_start_runs
            .get(&key)
            .and_then(|r| r.state)
            .map(|s| s.as_str())
    }

    /// Number of durable fight start run records currently retained.
    pub fn fight_start_run_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fight_start_runs
            .len()
    }

    /// Atomically prune expired, provably inactive `fight_start_runs` records.
    ///
    /// Never prunes active grants, pending reservations, within-retention records, records
    /// without a valid timestamp, or corrupt/untrusted persisted state. Pruning never releases
    /// consumed grant budget.
    pub fn prune_expired_fight_start_runs(&self) -> Result<usize, MaaError> {
        self.prune_expired_fight_start_runs_at(Utc::now())
    }

    pub fn prune_expired_fight_start_runs_at(&self, now: DateTime<Utc>) -> Result<usize, MaaError> {
        let (backup, pruned_count) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.fight_start_state_untrusted {
                return Err(policy_error(
                    "fight_state_untrusted",
                    "persisted fight start run state is unreadable; refusing pruning",
                ));
            }
            let prunable_keys = collect_prunable_fight_start_runs(&inner, now);
            if prunable_keys.is_empty() {
                return Ok(0);
            }
            let mut backup = Vec::with_capacity(prunable_keys.len());
            for key in prunable_keys {
                if let Some(record) = inner.fight_start_runs.remove(&key) {
                    backup.push((key, record));
                }
            }
            let pruned_count = backup.len();
            if pruned_count == 0 {
                return Ok(0);
            }
            inner.persist_revision = inner.persist_revision.saturating_add(1);
            (backup, pruned_count)
        };
        if let Err(e) = self.persist() {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            for (key, record) in backup {
                inner.fight_start_runs.entry(key).or_insert(record);
            }
            return Err(e);
        }
        self.record_event(
            "fight:start",
            "daemon",
            "pruned",
            "fight_start_runs_pruned",
            &format!("pruned {pruned_count} expired inactive fight start run record(s)"),
            None,
            Some("daemon"),
            None,
            None,
            PolicyRemaining::default(),
        );
        Ok(pruned_count)
    }
}

fn prune_checkpoints(inner: &mut PolicyInner, now: DateTime<Utc>) {
    inner.checkpoints.retain(|_, cp| {
        let age = (now - cp.recorded_at).num_seconds();
        (-5..=SANITY_CHECKPOINT_TTL_SECS).contains(&age)
    });
    while inner.checkpoints.len() >= MAX_CHECKPOINTS {
        let evict_key = inner
            .checkpoints
            .iter()
            .filter(|(_, cp)| cp.claimed_by.is_none())
            .min_by_key(|(_, cp)| cp.recorded_at)
            .or_else(|| {
                inner
                    .checkpoints
                    .iter()
                    .min_by_key(|(_, cp)| cp.recorded_at)
            })
            .map(|(k, _)| k.clone());
        let Some(key) = evict_key else {
            break;
        };
        inner.checkpoints.remove(&key);
    }
}
