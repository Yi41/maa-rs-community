# Policy P2 Long-Run Hardening Progress & Audit Report

- **Repository**: `https://github.com/Yi41/maa-rs-community`
- **Base Branch / HEAD**: `origin/fix/daily-mvp-policy-hardening` (`35780e7`)
- **Working Branch**: `fix/policy-longrun-hardening`
- **Core Commits**:
  1. `d25da28` — `fix(policy): bound fight run state retention`
  2. `6000b17` — `fix(policy): make run lock keys collision-safe`
- **Date**: 2026-12-23

---

## 1. Independent Architecture Review (Step 1)

Reviewed full call chains across `crates/maa-core/src/policy.rs`, `crates/maa-core/src/write.rs`, `crates/maa-core/src/lib.rs` (`RecordingSurface`), `crates/maa-core/src/control.rs`, `crates/maa-core/src/policy_hardening_tests.rs`, `crates/maa-daemon/src/main.rs`, `crates/maa-agent/src/execute.rs`, and `docs/adr/ADR-010-policy-hardening.md`.

### Key Findings (8 Questions)
1. **`MAX_FIGHT_START_RUNS` growth**: `PolicyInner::fight_start_runs` (`BTreeMap<String, FightStartRunRecord>`, cap `512`) was append-only across daemon restarts with no pruning path; after 512 historical AI fight starts, all future starts permanently failed with `fight_state_capacity_exhausted`. Furthermore, `MAX_POLICY_FILE` (`64 KiB`) could overflow before reaching 512 entries.
2. **Unbounded state accumulation**: `fight_start_runs` accumulated permanently on disk; revoked `Persistent` grants were also retained in `policy.json` on `persist()` even though `load()` filtered `!g.revoked`. In-memory `checkpoints` (600s TTL) are cleared on restart (noted as a minor future hygiene item for multi-month uninterrupted daemons).
3. **Safely prunable records**: Only `fight_start_runs` records whose owning grant is provably inactive (revoked, expired `TimeWindow`, missing in-memory `GrantLeaseBinding`, or absent after restart), have no in-flight `Reservation`, carry a valid RFC3339 `updated_at` timestamp, and have aged `>= FIGHT_START_RETENTION_SECS` (7 days). Untimestamped legacy records are never blindly evicted.
4. **Budget release risk**: Pruning removes only `fight_start_runs` lock records and never decrements `grant.used_count`, `grant.daily_used`, `grant.used_cost_units`, `daily_ledger`, or `builtin_usage`.
5. **`Accepted` / `Unknown` replay risk**: Both `Committed` and `UnknownCommitted` permanently lock `(grant_id, run_id)` while the owning grant is active or within the 7-day retention window. Consuming grants cannot be `Persistent`, so an inactive/expired/restarted grant can never authorize a new reservation.
6. **`run_lock_key` delimiter collision**: Both `run_lock_key(grant_id, run_id)` and inline `claim_key` (`reserve_at`) used `format!("{grant_id}:{run_id}")`, allowing delimiter injection (`("a:b", "c")` == `("a", "b:c")`).
7. **Legacy persisted data compatibility**: Persisted `policy.json` files from `35780e7` contain single-colon keys (`"grant-x:run-y"`) and `FightStartRunRecord` entries without `grant_id`/`updated_at`. Unambiguous single-colon keys must migrate safely; ambiguous (0 or `>=2` colons), malformed, empty, overlong, duplicate, or owner-mismatched records must fail closed (`*_untrusted = true`).
8. **Restart / concurrency / crash consistency**: `PolicyStore::persist()` serializes snapshots with `persist_lock` and uses temp-file + atomic rename; pruning must roll back in-memory removals on `persist()` error and restore auto-pruned records if a capacity-triggered `reserve_at` is denied or fails to persist.

---

## 2. Completed Changes (Steps 2 & 3)

### Commit 1: `d25da28` — `fix(policy): bound fight run state retention`
- **Files**: `crates/maa-core/src/policy.rs`, `crates/maa-core/src/policy_hardening_tests.rs`
- **Changes**:
  - Raised `MAX_POLICY_FILE` from `64 KiB` to `256 KiB` to prevent premature `policy_file_too_large` before reaching `MAX_FIGHT_START_RUNS` (512).
  - Added `FIGHT_START_RETENTION_SECS = 7 * 24 * 3600` (aligned with `MAX_TTL_SECONDS`).
  - Extended `FightStartRunRecord` with optional `grant_id` and `updated_at` (RFC3339 UTC), validated on `PolicyStore::load` (invalid timestamp -> `fight_start_state_untrusted = true`).
  - Added `fight_start_run_count()`, `prune_expired_fight_start_runs()`, `prune_expired_fight_start_runs_at(now)`, and `reserve_at(req, expected_policy_version, now)` with atomic persist, full in-memory rollback on persist error, audit logging, and automatic capacity-time pruning (restored on denial or persist failure via `FightReserveUndo.pruned_records`).
  - Filtered `!g.revoked` when persisting `Persistent` grants.
  - Added 12 targeted retention tests covering expired pruning, active grant protection, pending reservation protection, `Accepted` no-reconsume, `Unknown` no-retry, budget non-restoration, restart recovery, interrupted persist rollback, idempotent repeated prune, exact/future time boundaries, corrupt/bad-timestamp fail-closed, and concurrent prune + execution.

### Commit 2: `6000b17` — `fix(policy): make run lock keys collision-safe`
- **Files**: `crates/maa-core/src/policy.rs`, `crates/maa-core/src/policy_hardening_tests.rs`
- **Changes**:
  - Replaced `format!("{grant_id}:{run_id}")` across all call sites (including `claim_key` in `reserve_at`) with canonical length-prefixed encoding `encode_run_lock_key` / `decode_run_lock_key`: `v1:<grant_utf8_len>:<grant_id>|<run_utf8_len>:<run_id>`.
  - Enforced strict bounds (`MAX_LOCK_KEY_FIELD_BYTES = 256`, non-empty/non-whitespace-only fields), failing closed with `fight_run_untrusted` / `mall_run_untrusted`.
  - Implemented `migrate_lock_key_map` in `PolicyStore::load` for `fight_start_runs`, `daily_ledger.mall_run_states`, and `daily_ledger.mall_credit_runs`: upgrades unambiguous single-colon legacy keys to `v1`, and fails closed (`fight_start_state_untrusted` / `daily_ledger_untrusted`) on 0-colon, multi-colon, malformed `v1`, empty/overlong, colliding duplicate keys, or `record.grant_id` mismatch.
  - Added 10 targeted lock-key tests covering delimiter injection, empty/whitespace fields, Unicode round-trip & distinctness, overlong ASCII/UTF-8 fields, prefix relationships, field swap, duplicate replay, cross-process deterministic golden vectors, persisted recovery + fail-closed legacy migration, and concurrent special-ID requests.

---

## 3. Global Policy Security Re-Audit (Step 4)

- **Authorization**: `--allow-ai-consuming` defaults to `false` in both `maa-daemon` and `maa-agent`; AI cannot self-approve; Human Active Lease precedence, epoch invalidation, revoke, and kill switch remain intact and covered by tests.
- **Budgets**: Hard redlines, sanity floor, `FIGHT_FIXED_SANITY_COST = 6`, default `max_runs = 1` (`allow_ai_multi_run` default `false`), and `GrantLeaseBinding` are unchanged.
- **Idempotency**: `command_id` dedup, `Accepted` and `Unknown` lock preservation, and restart budget persistence are intact.
- **Consuming Entrypoints**: All device writes route through `DeviceWriteExecutor::execute_input` -> `PolicyStore::reserve` -> `commit_detailed_outcome` / `rollback_detailed` with `WriteAuthorization` enforced in `RecordingSurface::execute_input`.

---

## 4. Test Gate Results (Step 5)

| Gate | Command | Result |
|---|---|---|
| Format | `cargo fmt --all -- --check` | **PASS** |
| Clippy | `cargo clippy --workspace --all-targets --locked -- -D warnings` | **PASS** (0 warnings) |
| Schemas | `cargo run -q -p xtask -- schemas --check` | **PASS** (15/15 files) |
| Hash Manifest | `cargo run -q -p xtask -- hash-manifest --check` | **PASS** (24/24 files) |
| Workspace Tests | `cargo test --workspace --locked --no-fail-fast` | **426 passed / 0 failed / 0 ignored** (baseline `35780e7`: 403 passed / 1 failed; +22 new Policy P2 tests + restored pinned `m2_coverage` all passing) |
| `maa-core` lib tests | `cargo test -p maa-core --locked --lib` | **72/72 PASS** |
| `xtask validate-resource` | `cargo run -q -p xtask -- validate-resource` | **PASS** (`errors=0`, `digests_checked=true`, 91 files / 4076 nodes) |
| `xtask ocr-golden` | `cargo run -q -p xtask -- ocr-golden` | **PASS** (`matched_text="今日配给"`, `score=0.999256`, `elapsed_ms=82`, hashes verified) |
| `xtask startup-coverage` | `cargo run -q -p xtask -- startup-coverage` | **PASS** |
| `xtask m2-coverage` | `cargo run -q -p xtask -- m2-coverage` | **PASS** |

Pinned external resource `vendor/MaaAssistantArknights/resource` (`bf524a20b2c1028940f9fa00aeb46e11de65bde9`) was restored via streaming archive extraction from `codeload.github.com` (gitignored, working tree clean).

---

## 5. Independent Adversarial Audit (Step 7)

- **P0 Security Issues Found**: None.
- **Verified Invariants**:
  - Pruning never decrements or restores consumed budget.
  - Active grants, in-flight reservations, within-7-day records, and untimestamped legacy records are never pruned.
  - `UnknownCommitted` is never auto-retried.
  - `encode_run_lock_key` / `decode_run_lock_key` is mathematically injective on all valid `(grant_id, run_id)` pairs; `claim_key` also uses canonical encoding.
  - Ambiguous/malformed/colliding/tampered persisted keys fail closed without dropping locks or restoring budget.
- **Residual Risks / Deferred Hygiene (Non-P0)**:
  - **Extreme backward wall-clock jump (>7 days) within a single live process**: If an unrevoked expired grant's old `fight_start_runs` record is pruned after 7 days and the host clock jumps backward by >7 days without daemon restart, `grant.used_count` still prevents budget restoration, though remaining unused runs on a multi-run grant could see the earlier `run_id` cleared. Mitigated in practice because consuming grants are short-lived `TimeWindow`/`Run`/`Session` grants.
  - **In-memory `checkpoints` growth**: `PolicyInner::checkpoints` (600s TTL) is cleared on restart; in a multi-month uninterrupted daemon, adding periodic eviction of expired checkpoints is recommended in a future hygiene pass.
  - **`ocr-eval` (`vendor/MaaTestSet`)**: Still requires `vendor/MaaTestSet` (`dfb2238c3882a396026d9963e0b5c6fcc6c858c4`); all `vendor/MaaAssistantArknights/resource` checks (`validate-resource`, `ocr-golden`, `startup-coverage`, `m2-coverage`, and full 426/426 workspace tests) are now verified green.

---

## 6. Next Steps

1. Apply the generated `git format-patch` series onto `fix/policy-longrun-hardening` locally (`git am 000*.patch`) and push to origin.
2. Run `m2-coverage` / `ocr-golden` on a local machine with `vendor/MaaAssistantArknights/resource` checked out at `bf524a20b2c1028940f9fa00aeb46e11de65bde9`.
3. Only after CI confirms this checkpoint green, proceed to the next independent milestone (Loopback HTTP/SSE or other roadmap items).
