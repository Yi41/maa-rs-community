use super::*;
use maa_types::policy::{GrantConditions, PolicyBudget};

fn req(actor: &str) -> PolicyRequest {
    PolicyRequest {
        capability: "input:tap".into(),
        actor: actor.into(),
        source: "test".into(),
        command_id: Some("cmd-1".into()),
        ..PolicyRequest::default()
    }
}
fn grant(scope: GrantScope) -> GrantRequest {
    GrantRequest {
        capability: "input:tap".into(),
        subject: "human".into(),
        scope,
        budget: PolicyBudget {
            count: Some(2),
            cooldown_ms: Some(50),
            ..PolicyBudget::default()
        },
        ..GrantRequest::default()
    }
}

#[test]
fn ask_then_budget_then_revoke() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let t0 = Utc::now();
    assert_eq!(
        p.authorize_at(&req("human"), t0).reason_code,
        "policy_approval_required"
    );
    let g = p.grant(grant(GrantScope::Session), "human", None).unwrap();
    assert!(p.authorize_at(&req("human"), t0).allowed);
    assert_eq!(
        p.authorize_at(&req("human"), t0 + chrono::Duration::milliseconds(10))
            .reason_code,
        "policy_cooldown"
    );
    assert!(
        p.authorize_at(&req("human"), t0 + chrono::Duration::milliseconds(60))
            .allowed
    );
    assert_eq!(
        p.authorize_at(&req("human"), t0 + chrono::Duration::milliseconds(120))
            .reason_code,
        "policy_budget_exhausted"
    );
    p.revoke(&g.id, "human").unwrap();
    assert_eq!(
        p.authorize_at(&req("human"), t0 + chrono::Duration::milliseconds(180))
            .reason_code,
        "policy_approval_required"
    );
}

#[test]
fn run_scope_expiry_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let mut g = grant(GrantScope::ThisRun);
    g.run_id = Some("run-a".into());
    p.grant(g, "human", None).unwrap();
    let mut r = req("human");
    r.run_id = Some("run-b".into());
    assert_eq!(p.authorize(&r).reason_code, "policy_approval_required");
    let mut persistent = grant(GrantScope::Persistent);
    persistent.budget.cooldown_ms = None;
    p.grant(persistent, "human", None).unwrap();
    let loaded = PolicyStore::load(dir.path(), true);
    assert_eq!(loaded.status(10).grants.len(), 1);
    assert!(!PolicyStore::load(dir.path(), false)
        .status(10)
        .grants
        .iter()
        .any(|g| !g.revoked));
}

#[test]
fn ai_cannot_use_human_grant_and_kill_revokes_ai() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    p.grant(grant(GrantScope::Session), "human", None).unwrap();
    assert!(!p.authorize(&req("ai")).allowed);
    let mut ai = grant(GrantScope::Persistent);
    ai.subject = "ai".into();
    p.grant(ai, "human", None).unwrap();
    assert!(p.authorize(&req("ai")).allowed);
    p.on_kill_switch();
    assert!(!p.authorize(&req("ai")).allowed);
}

#[test]
fn conditions_fail_closed_and_audited() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let mut g = grant(GrantScope::Session);
    g.conditions.min_resources.insert("sanity".into(), 10.0);
    g.conditions.allowed_task_types = vec!["StartUp".into()];
    p.grant(g, "human", None).unwrap();
    assert_eq!(
        p.authorize(&req("human")).reason_code,
        "policy_condition_failed"
    );
    let mut r = req("human");
    r.task_type = Some("StartUp".into());
    r.observed_resources.insert("sanity".into(), 20.0);
    assert!(p.authorize(&r).allowed);
    let st = p.status(20);
    assert!(st
        .recent_audit
        .iter()
        .all(|a| a.run_id.as_deref() != Some("token")));
    assert_eq!(st.recent_audit[0].decision, "allowed");
}

#[test]
fn auto_deny_remembered_blocks_and_is_audited() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let mut g = grant(GrantScope::Session);
    g.effect = GrantEffect::AutoDeny;
    g.budget.cooldown_ms = None;
    let created = p.grant(g, "human", None).unwrap();
    let d = p.authorize(&req("human"));
    assert!(!d.allowed);
    assert_eq!(d.mode, PolicyMode::AutoDeny);
    assert_eq!(d.reason_code, "policy_denied");
    let st = p.status(5);
    assert_eq!(st.recent_audit[0].decision, "denied");
    p.revoke(&created.id, "human").unwrap();
    assert_eq!(
        p.authorize(&req("human")).reason_code,
        "policy_approval_required"
    );
}

#[test]
fn invalid_and_unbounded_grants_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let mut bad = grant(GrantScope::Session);
    bad.capability = "shell".into();
    assert!(p.grant(bad, "human", None).is_err());
    let mut bad_subject = grant(GrantScope::Session);
    bad_subject.subject = "root".into();
    assert!(p.grant(bad_subject, "human", None).is_err());
    let mut zero = grant(GrantScope::Session);
    zero.budget.count = Some(0);
    assert!(p.grant(zero, "human", None).is_err());
    let mut window = grant(GrantScope::TimeWindow);
    assert!(p.grant(window.clone(), "human", None).is_err());
    window.ttl_seconds = Some(1);
    assert!(p.grant(window, "human", None).is_ok());
    let mut once = grant(GrantScope::Once);
    once.budget.count = Some(99);
    let g = p.grant(once, "human", None).unwrap();
    assert_eq!(g.budget.count, Some(1));
}

#[test]
fn cost_budget_and_task_metadata_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let mut g = grant(GrantScope::Session);
    g.budget.count = Some(10);
    g.budget.cooldown_ms = None;
    g.budget.cost_units = Some(5.0);
    g.budget.resource_kind = Some("lmd".into());
    g.conditions.allowed_task_types = vec!["StartUp".into()];
    p.grant(g, "human", None).unwrap();
    let mut r = req("human");
    r.task_type = Some("StartUp".into());
    r.cost_units = 3.0;
    r.resource_kind = Some("lmd".into());
    assert!(p.authorize(&r).allowed);
    let mut over = r.clone();
    over.cost_units = 3.0;
    assert_eq!(p.authorize(&over).reason_code, "policy_budget_exhausted");
    let mut other_kind = r.clone();
    other_kind.cost_units = 1.0;
    other_kind.resource_kind = Some("other_resource".into());
    assert_eq!(
        p.authorize(&other_kind).reason_code,
        "policy_budget_exhausted"
    );
    let mut redline_kind = r.clone();
    redline_kind.cost_units = 1.0;
    redline_kind.resource_kind = Some("orundum".into());
    assert_eq!(
        p.authorize(&redline_kind).reason_code,
        "ERR_POLICY_DENY_HARD_REDLINE"
    );
    let mut other_task = r.clone();
    other_task.task_type = Some("Award".into());
    other_task.cost_units = 0.0;
    assert_eq!(
        p.authorize(&other_task).reason_code,
        "policy_condition_failed"
    );
    // Unknown task metadata fails closed as task:consuming; Mission is an explicit alias.
    assert_eq!(maa_types::task::task_capability("Fight"), "task:consuming");
    assert_eq!(
        maa_types::task::task_capability("UnknownTask"),
        "task:consuming"
    );
    assert_eq!(maa_types::task::task_capability("StartUp"), "task:start");
    assert_eq!(maa_types::task::task_capability("Mission"), "task:start");
}

#[test]
fn builtin_budget_commit_releases_reserved_and_returns_real_remaining() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let mut r = req("human");
    r.capability = "capture".into();
    r.source = "test".into();
    let now = Utc::now();
    let (key, limit) = builtin_key_and_limit(&r, now);
    assert_eq!(limit, 10_000);
    // Leave exactly four units of headroom in the builtin counter.
    {
        let mut inner = p.inner.lock().unwrap();
        inner.builtin_usage.insert(key.clone(), limit - 4);
    }
    let expected_remaining = [3u64, 2, 1, 0];
    for (i, expected) in expected_remaining.iter().enumerate() {
        let (decision, ticket) = p.reserve(&r, None).unwrap();
        assert!(decision.allowed, "reserve #{i} should be allowed");
        assert_eq!(
            decision.used_count,
            Some(limit - 4 + i as u64),
            "reserve used_count is real committed usage before this action"
        );
        let tid = ticket.expect("allowed builtin reserve returns a ticket");
        let (used, remaining) = p.commit_detailed(tid).unwrap();
        assert_eq!(used, limit - 4 + i as u64 + 1);
        assert_eq!(remaining.count, Some(*expected));
    }
    // The reservation counter must be fully released after commits (no leak).
    {
        let inner = p.inner.lock().unwrap();
        assert!(inner.reservations.is_empty());
        assert!(
            !inner.builtin_reserved.contains_key(&key),
            "builtin_reserved leaked: {:?}",
            inner.builtin_reserved
        );
        assert_eq!(inner.builtin_usage.get(&key), Some(&limit));
    }
    // Fifth request is rejected; no reservation/ticket is allocated.
    let (decision, ticket) = p.reserve(&r, None).unwrap();
    assert!(!decision.allowed);
    assert_eq!(decision.reason_code, "policy_budget_exhausted");
    assert_eq!(decision.remaining.count, Some(0));
    assert_eq!(decision.used_count, Some(limit));
    assert!(ticket.is_none());
}

#[test]
fn used_count_hint_reports_real_committed_usage_for_builtin_and_grants() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let mut capture = req("human");
    capture.capability = "capture".into();
    let first = p.authorize(&capture);
    assert!(first.allowed);
    assert_eq!(first.used_count, Some(1));
    assert_eq!(first.remaining.count, Some(9_999));
    let second = p.authorize(&capture);
    assert_eq!(second.used_count, Some(2));

    let mut g = grant(GrantScope::Session);
    g.budget.count = Some(5);
    g.budget.cooldown_ms = None;
    p.grant(g, "human", None).unwrap();
    let (decision, ticket) = p.reserve(&req("human"), None).unwrap();
    assert!(decision.allowed);
    assert_eq!(
        decision.used_count,
        Some(0),
        "reserve must not count in-flight reservations as used"
    );
    let (_used, _remaining) = p.commit_detailed(ticket.unwrap()).unwrap();
    let (decision2, ticket2) = p.reserve(&req("human"), None).unwrap();
    assert!(decision2.allowed);
    assert_eq!(decision2.used_count, Some(1));
    p.rollback(ticket2.unwrap());
}

#[test]
fn auto_deny_wins_over_later_auto_allow_matching_same_request() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let mut deny = grant(GrantScope::Session);
    deny.effect = GrantEffect::AutoDeny;
    deny.budget.cooldown_ms = None;
    p.grant(deny, "human", None).unwrap();
    let mut allow = grant(GrantScope::Session);
    allow.budget.count = Some(5);
    allow.budget.cooldown_ms = None;
    p.grant(allow, "human", None).unwrap();
    let d = p.authorize(&req("human"));
    assert!(
        !d.allowed,
        "AutoDeny must not be overridden by later AutoAllow"
    );
    assert_eq!(d.mode, PolicyMode::AutoDeny);
    assert_eq!(d.reason_code, "policy_denied");
}

#[test]
fn hard_redline_precedes_grant_budget_and_conditions() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let mut g = grant(GrantScope::Session);
    g.budget.count = Some(1);
    g.budget.cooldown_ms = None;
    g.conditions.allowed_task_types = vec!["StartUp".into()];
    p.grant(g, "human", None).unwrap();
    let mut ok = req("human");
    ok.task_type = Some("StartUp".into());
    assert!(p.authorize(&ok).allowed);
    // Grant budget is now exhausted and conditions would fail too; the redline still wins.
    let mut red = req("human");
    red.task_type = Some("Recruit".into());
    let d = p.authorize(&red);
    assert!(!d.allowed);
    assert_eq!(d.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
    let mut red2 = req("human");
    red2.task_type = Some("StartUp".into());
    red2.resource_kind = Some("orundum".into());
    let d2 = p.authorize(&red2);
    assert_eq!(d2.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
    // Builtin auto_allow capability still returns the redline code before evaluating budget.
    let mut builtin_red = req("human");
    builtin_red.capability = "capture".into();
    builtin_red.task_type = Some("Recruit".into());
    let d3 = p.authorize(&builtin_red);
    assert!(!d3.allowed);
    assert_eq!(d3.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
}

#[test]
fn persistent_grant_commit_usage_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    {
        let p = PolicyStore::load(dir.path(), true);
        let mut g = grant(GrantScope::Persistent);
        g.budget.count = Some(5);
        g.budget.daily_limit = Some(5);
        g.budget.cooldown_ms = None;
        g.budget.cost_units = Some(10.0);
        p.grant(g, "human", None).unwrap();
        let mut r = req("human");
        r.cost_units = 1.5;
        let (decision, ticket) = p.reserve(&r, None).unwrap();
        assert!(decision.allowed);
        let tid = ticket.unwrap();
        let (used, remaining) = p.commit_detailed(tid).unwrap();
        assert_eq!(used, 1);
        assert_eq!(remaining.count, Some(4));
        assert_eq!(remaining.daily_count, Some(4));
        assert_eq!(remaining.cost_units, Some(8.5));
        let (decision2, ticket2) = p.reserve(&r, None).unwrap();
        assert!(decision2.allowed);
        let (used2, _) = p.commit_detailed(ticket2.unwrap()).unwrap();
        assert_eq!(used2, 2);
        let day = day_key(Utc::now());
        let st = p.status(10);
        assert_eq!(st.grants[0].used_count, 2);
        assert_eq!(st.grants[0].daily_used.get(&day), Some(&2));
    }
    let loaded = PolicyStore::load(dir.path(), true);
    let st = loaded.status(10);
    assert_eq!(st.grants.len(), 1);
    let g = &st.grants[0];
    let day = day_key(Utc::now());
    assert_eq!(g.used_count, 2, "used_count must be restored after restart");
    assert_eq!(g.daily_used.get(&day), Some(&2));
    assert_eq!(g.used_cost_units, 3.0);
    assert!(g.last_used_at.is_some());
    let persisted: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("policy.json")).unwrap())
            .unwrap();
    assert!(persisted["persist_revision"].as_u64().unwrap() >= 3);
    assert!(std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .all(|e| !e.file_name().to_string_lossy().ends_with(".tmp")));
}

#[test]
fn concurrent_persist_never_overwrites_with_stale_snapshot() {
    use std::sync::{Arc, Barrier};

    let dir = tempfile::tempdir().unwrap();
    let p = Arc::new(PolicyStore::load(dir.path(), true));
    let mut g = grant(GrantScope::Persistent);
    g.budget.count = Some(100);
    g.budget.daily_limit = Some(100);
    g.budget.cooldown_ms = None;
    g.budget.cost_units = Some(100.0);
    p.grant(g, "human", None).unwrap();
    let version = p.version();
    let barrier = Arc::new(Barrier::new(20));
    let mut handles = Vec::new();
    for i in 0..20u64 {
        let p = p.clone();
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            let mut r = req("human");
            r.command_id = Some(format!("persist-concurrent-{i}"));
            r.cost_units = 1.0;
            barrier.wait();
            let (decision, ticket) = p.reserve(&r, Some(version)).unwrap();
            assert!(
                decision.allowed,
                "reserve {i} denied: {}",
                decision.reason_code
            );
            p.commit_detailed(ticket.unwrap()).unwrap()
        }));
    }
    for h in handles {
        let (used, _remaining) = h.join().unwrap();
        assert!((1..=20).contains(&used));
    }
    let st = p.status(10);
    let grant = &st.grants[0];
    assert_eq!(grant.used_count, 20);
    let day = day_key(Utc::now());
    assert_eq!(grant.daily_used.get(&day), Some(&20));
    assert_eq!(grant.used_cost_units, 20.0);
    let file = dir.path().join("policy.json");
    let persisted: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(persisted["grants"][0]["used_count"], 20);
    assert_eq!(persisted["grants"][0]["used_cost_units"], 20.0);
    assert_eq!(persisted["persist_revision"], 21);
    assert!(std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .all(|e| !e.file_name().to_string_lossy().ends_with(".tmp")));
    drop(p);
    let loaded = PolicyStore::load(dir.path(), true);
    assert_eq!(loaded.status(10).grants[0].used_count, 20);
    assert_eq!(loaded.status(10).grants[0].used_cost_units, 20.0);
}

#[test]
fn audit_ids_are_bounded_and_redacted() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let mut r = req("human");
    r.command_id = Some("token=abcdef0123456789abcdef0123456789".into());
    let d = p.authorize(&r);
    assert!(!d.allowed);
    let text = serde_json::to_string(&p.status(10)).unwrap();
    assert!(text.contains("***"), "{text}");
    assert!(!text.contains("abcdef0123456789"), "{text}");
}

#[test]
fn fight_capabilities_defaults_and_human_only_grant() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let st = p.status(1);
    assert_eq!(
        st.capabilities.get("fight:inspect"),
        Some(&PolicyMode::AutoAllow)
    );
    assert_eq!(st.capabilities.get("fight:start"), Some(&PolicyMode::Ask));
    let g = GrantRequest {
        capability: "fight:start".into(),
        subject: "gui".into(),
        scope: GrantScope::Session,
        budget: PolicyBudget {
            count: Some(2),
            cooldown_ms: None,
            ..PolicyBudget::default()
        },
        ..GrantRequest::default()
    };
    for bad in ["ai", "automation", "system", ""] {
        assert!(
            p.grant_bound(
                g.clone(),
                bad,
                None,
                Some(GrantLeaseBinding {
                    lease_holder: "gui".into(),
                    epoch: 1,
                })
            )
            .is_err(),
            "authorized_by={bad:?} must be denied"
        );
    }
    for good in ["human", "gui", "cli"] {
        p.grant_bound(
            g.clone(),
            good,
            None,
            Some(GrantLeaseBinding {
                lease_holder: "gui".into(),
                epoch: 1,
            }),
        )
        .unwrap();
    }
}

#[test]
fn fight_hard_redline_markers_block_even_with_grant() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let mut g = GrantRequest {
        capability: "fight:start".into(),
        subject: "gui".into(),
        scope: GrantScope::Session,
        budget: PolicyBudget {
            count: Some(10),
            cooldown_ms: None,
            ..PolicyBudget::default()
        },
        ..GrantRequest::default()
    };
    g.conditions.allowed_task_types = vec!["FightStart".into()];
    p.grant_bound(
        g,
        "human",
        None,
        Some(GrantLeaseBinding {
            lease_holder: "gui".into(),
            epoch: 1,
        }),
    )
    .unwrap();
    for kind in ["sanity", "medicine", "stone", "originium", "orundum"] {
        let d = p.authorize(&PolicyRequest {
            capability: "fight:start".into(),
            actor: "gui".into(),
            source: "task_engine".into(),
            task_type: Some("FightStart".into()),
            resource_kind: Some(kind.into()),
            lease_holder: Some("gui".into()),
            epoch: Some(1),
            ..PolicyRequest::default()
        });
        assert!(!d.allowed, "resource_kind={kind}");
        assert_eq!(d.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
    }
    for task in [
        "UseMedicine",
        "MedicineConfirm",
        "UseStone",
        "StoneConfirmWait",
        "CloseStonePage",
    ] {
        let d = p.authorize(&PolicyRequest {
            capability: "fight:start".into(),
            actor: "gui".into(),
            source: "task_engine".into(),
            task_type: Some(task.into()),
            lease_holder: Some("gui".into()),
            epoch: Some(1),
            ..PolicyRequest::default()
        });
        assert!(!d.allowed, "task_type={task}");
        assert_eq!(d.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
    }
    let ok = p.authorize(&PolicyRequest {
        capability: "fight:start".into(),
        actor: "gui".into(),
        source: "task_engine".into(),
        task_type: Some("FightStart".into()),
        resource_kind: Some("lmd".into()),
        lease_holder: Some("gui".into()),
        epoch: Some(1),
        ..PolicyRequest::default()
    });
    assert!(
        ok.allowed,
        "safe lmd context should still be grantable: {}",
        ok.reason_code
    );
}

#[test]
fn sanity_inspect_is_auto_allowed_but_sanity_redlines_stay() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    assert_eq!(
        p.status(1).capabilities.get("sanity:inspect"),
        Some(&PolicyMode::AutoAllow)
    );
    assert!(!is_consuming_capability("sanity:inspect"));
    let base = PolicyRequest {
        capability: "sanity:inspect".into(),
        actor: "core".into(),
        source: "task_engine".into(),
        run_id: Some("run-sanity-inspect".into()),
        task_type: Some("SanityInspect".into()),
        ..PolicyRequest::default()
    };
    let (d, ticket) = p.reserve(&base, None).unwrap();
    assert!(d.allowed, "{}", d.reason_code);
    let (used, remaining) = p.commit_detailed(ticket.unwrap()).unwrap();
    assert_eq!((used, remaining.count), (1, Some(63)));
    // The exemption is for the exact task name; it unlocks neither look-alikes nor spending.
    for (task, kind) in [
        ("SanityInspect", Some("sanity")),
        ("SanityInspectAndUse", None),
        ("UseSanityPotion", None),
    ] {
        let d = p.authorize(&PolicyRequest {
            task_type: Some(task.into()),
            resource_kind: kind.map(str::to_string),
            ..base.clone()
        });
        assert!(!d.allowed, "{task} {kind:?}");
        assert_eq!(d.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
    }
    // A SanityInspect run can never tap: `input:tap` stays Ask for it.
    let tap = p.authorize(&PolicyRequest {
        capability: "input:tap".into(),
        ..base
    });
    assert!(!tap.allowed);
}

#[test]
fn award_inspect_is_bounded_and_grants_no_input() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    assert!(!is_consuming_capability("award:inspect"));
    let base = PolicyRequest {
        capability: "award:inspect".into(),
        actor: "core".into(),
        source: "task_engine".into(),
        run_id: Some("run-award-inspect".into()),
        task_type: Some("AwardInspect".into()),
        ..PolicyRequest::default()
    };
    let (d, ticket) = p.reserve(&base, None).unwrap();
    assert!(d.allowed, "{}", d.reason_code);
    let (used, remaining) = p.commit_detailed(ticket.unwrap()).unwrap();
    assert_eq!((used, remaining.count), (1, Some(63)));
    // `Award` may tap by default; its read-only sibling must not inherit that.
    for capability in ["input:tap", "input:swipe"] {
        let d = p.authorize(&PolicyRequest {
            capability: capability.into(),
            ..base.clone()
        });
        assert!(!d.allowed, "{capability}");
    }
}

#[test]
fn fight_inspect_budget_is_single_counted_per_request() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let req = PolicyRequest {
        capability: "fight:inspect".into(),
        actor: "core".into(),
        source: "task_engine".into(),
        run_id: Some("run-fight-inspect".into()),
        task_id: Some(7),
        task_type: Some("FightInspect".into()),
        ..PolicyRequest::default()
    };
    let (d1, t1) = p.reserve(&req, None).unwrap();
    assert!(d1.allowed);
    assert_eq!(d1.reason_code, "auto_allow");
    let (used1, rem1) = p.commit_detailed(t1.unwrap()).unwrap();
    assert_eq!(used1, 1);
    assert_eq!(rem1.count, Some(63));
    let (d2, t2) = p.reserve(&req, None).unwrap();
    assert!(d2.allowed);
    let (used2, rem2) = p.commit_detailed(t2.unwrap()).unwrap();
    assert_eq!(used2, 2);
    assert_eq!(rem2.count, Some(62));
    assert_eq!(
        p.status(2)
            .recent_audit
            .iter()
            .filter(|a| a.capability == "fight:inspect")
            .count(),
        2
    );
}

#[test]
fn recruit_capabilities_defaults_human_only_and_redline_markers() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let st = p.status(1);
    assert_eq!(
        st.capabilities.get("recruit:inspect"),
        Some(&PolicyMode::AutoAllow)
    );
    assert_eq!(st.capabilities.get("recruit:start"), Some(&PolicyMode::Ask));
    let mut g = GrantRequest {
        capability: "recruit:start".into(),
        subject: "gui".into(),
        scope: GrantScope::Session,
        budget: PolicyBudget {
            count: Some(10),
            cooldown_ms: None,
            ..PolicyBudget::default()
        },
        ..GrantRequest::default()
    };
    g.conditions.allowed_task_types = vec!["RecruitStart".into()];
    for bad in ["ai", "automation", "system", ""] {
        assert!(
            p.grant_bound(
                g.clone(),
                bad,
                None,
                Some(GrantLeaseBinding {
                    lease_holder: "gui".into(),
                    epoch: 1,
                })
            )
            .is_err(),
            "authorized_by={bad:?} must be denied"
        );
    }
    let granted = p
        .grant_bound(
            g,
            "human",
            None,
            Some(GrantLeaseBinding {
                lease_holder: "gui".into(),
                epoch: 1,
            }),
        )
        .unwrap();
    for kind in [
        "expedite",
        "urgency",
        "sanity",
        "medicine",
        "stone",
        "originium",
        "orundum",
        "mall",
        "store",
        "purchase",
        "recruit",
    ] {
        let d = p.authorize(&PolicyRequest {
            capability: "recruit:start".into(),
            actor: "gui".into(),
            source: "task_engine".into(),
            task_type: Some("RecruitStart".into()),
            resource_kind: Some(kind.into()),
            lease_holder: Some("gui".into()),
            epoch: Some(1),
            ..PolicyRequest::default()
        });
        assert!(!d.allowed, "resource_kind={kind}");
        assert_eq!(d.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
    }
    // Generic Recruit task type remains hard-redline; the two slice task types are not.
    for task in ["Recruit", "RecruitNow", "RecruitRefresh"] {
        let d = p.authorize(&PolicyRequest {
            capability: "recruit:start".into(),
            actor: "gui".into(),
            source: "task_engine".into(),
            task_type: Some(task.into()),
            lease_holder: Some("gui".into()),
            epoch: Some(1),
            ..PolicyRequest::default()
        });
        assert!(!d.allowed, "task_type={task}");
        assert_eq!(d.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
    }
    let ok = p.authorize(&PolicyRequest {
        capability: "recruit:start".into(),
        actor: "gui".into(),
        source: "task_engine".into(),
        task_type: Some("RecruitStart".into()),
        resource_kind: Some("permit".into()),
        lease_holder: Some("gui".into()),
        epoch: Some(1),
        ..PolicyRequest::default()
    });
    assert!(
        ok.allowed,
        "permit context should be grantable: {}",
        ok.reason_code
    );
    let st = p.status(20);
    assert_eq!(
        st.grants.len(),
        1,
        "only the human-authorized grant should exist (id={})",
        granted.id
    );
}

#[test]
fn recruit_ai_start_requires_daemon_verified_nine_hour_proof() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let base = PolicyRequest {
        capability: "recruit:start".into(),
        actor: "ai".into(),
        actor_kind: Some("ai".into()),
        lease_holder: Some("ai".into()),
        epoch: Some(1),
        source: "task_engine".into(),
        task_type: Some("RecruitStart".into()),
        resource_kind: Some("permit".into()),
        ..PolicyRequest::default()
    };
    let denied = p.authorize(&base);
    assert!(!denied.allowed, "{denied:?}");
    assert_eq!(denied.reason_code, "recruit_nine_hour_unverified");
    let mut unverified = base.clone();
    unverified.recruit_time_verified = Some(false);
    let denied_false = p.authorize(&unverified);
    assert!(!denied_false.allowed);
    assert_eq!(denied_false.reason_code, "recruit_nine_hour_unverified");
    let mut verified = base;
    verified.recruit_time_verified = Some(true);
    let decision = p.authorize(&verified);
    assert_ne!(
        decision.reason_code, "recruit_nine_hour_unverified",
        "daemon proof must pass the timer guard into normal policy checks: {decision:?}"
    );
}

#[test]
fn recruit_inspect_budget_is_single_counted_per_request() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let req = PolicyRequest {
        capability: "recruit:inspect".into(),
        actor: "core".into(),
        source: "task_engine".into(),
        run_id: Some("run-recruit-inspect".into()),
        task_id: Some(9),
        task_type: Some("RecruitInspect".into()),
        ..PolicyRequest::default()
    };
    let (d1, t1) = p.reserve(&req, None).unwrap();
    assert!(d1.allowed);
    assert_eq!(d1.reason_code, "auto_allow");
    let (used1, rem1) = p.commit_detailed(t1.unwrap()).unwrap();
    assert_eq!(used1, 1);
    assert_eq!(rem1.count, Some(63));
    let (d2, t2) = p.reserve(&req, None).unwrap();
    assert!(d2.allowed);
    let (used2, rem2) = p.commit_detailed(t2.unwrap()).unwrap();
    assert_eq!(used2, 2);
    assert_eq!(rem2.count, Some(62));
}

#[test]
fn consuming_grants_forbid_any_persistent_and_bind_lease_epoch() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let binding = |epoch| GrantLeaseBinding {
        lease_holder: "gui".into(),
        epoch,
    };
    let base = |cap: &str| GrantRequest {
        capability: cap.into(),
        subject: "gui".into(),
        scope: GrantScope::Session,
        budget: PolicyBudget {
            count: Some(10),
            ..PolicyBudget::default()
        },
        conditions: GrantConditions {
            allowed_task_types: vec!["FightStart".into(), "MailClaim".into()],
            ..GrantConditions::default()
        },
        ..GrantRequest::default()
    };
    // Consuming grants require an explicit, non-empty lease holder + epoch binding.
    assert!(p.grant(base("fight:start"), "human", None).is_err());
    assert!(p
        .grant_bound(
            base("fight:start"),
            "human",
            None,
            Some(GrantLeaseBinding {
                lease_holder: "".into(),
                epoch: 1,
            })
        )
        .is_err());
    assert!(p
        .grant_bound(base("fight:start"), "human", None, Some(binding(0)))
        .is_err());
    // subject=any and persistent are forbidden for every consuming capability.
    for cap in CONSUMING_CAPABILITIES {
        let mut any = base(cap);
        any.subject = "any".into();
        let err = p
            .grant_bound(any, "human", None, Some(binding(1)))
            .unwrap_err();
        assert!(
            err.message.contains("subject=any"),
            "{cap}: {}",
            err.message
        );
        let mut persistent = base(cap);
        persistent.scope = GrantScope::Persistent;
        let err = p
            .grant_bound(persistent, "human", None, Some(binding(1)))
            .unwrap_err();
        assert!(err.message.contains("persistent"), "{cap}: {}", err.message);
    }
    let created = p
        .grant_bound(base("fight:start"), "human", None, Some(binding(1)))
        .unwrap();
    let request = |holder: &str, epoch: u64| PolicyRequest {
        capability: "fight:start".into(),
        actor: holder.into(),
        source: "task_engine".into(),
        task_type: Some("FightStart".into()),
        lease_holder: Some(holder.into()),
        epoch: Some(epoch),
        ..PolicyRequest::default()
    };
    for _ in 0..3 {
        let d = p.authorize(&request("gui", 1));
        assert!(
            d.allowed,
            "bound lease epoch 1 should allow: {}",
            d.reason_code
        );
        assert_eq!(d.grant_id.as_deref(), Some(created.id.as_str()));
    }
    // Wrong epoch (lease rotation), wrong holder, or missing lease/epoch never matches.
    for stale in [
        request("gui", 2),
        request("cli", 1),
        PolicyRequest {
            capability: "fight:start".into(),
            actor: "gui".into(),
            source: "task_engine".into(),
            task_type: Some("FightStart".into()),
            ..PolicyRequest::default()
        },
    ] {
        let d = p.authorize(&stale);
        assert!(
            !d.allowed,
            "stale/unbound request must not match consuming grant"
        );
        assert_eq!(d.reason_code, "policy_approval_required");
    }
    // Restart (reload from disk) drops the session grant and any old lease/epoch binding.
    let reloaded = PolicyStore::load(dir.path(), true);
    let restarted = reloaded.authorize(&request("gui", 1));
    assert!(
        !restarted.allowed,
        "session consuming grant must not survive restart"
    );
    assert_eq!(restarted.reason_code, "policy_approval_required");
    // Kill switch invalidates consuming grants even for human/gui subjects.
    p.on_kill_switch();
    let after = p.authorize(&request("gui", 1));
    assert!(!after.allowed);
    assert_eq!(after.reason_code, "policy_approval_required");
    let st = p.status(10);
    let g = st.grants.iter().find(|g| g.id == created.id).unwrap();
    assert!(g.revoked);
    // Non-consuming grants keep the old unbound behavior.
    let tap = GrantRequest {
        capability: "input:tap".into(),
        subject: "ai".into(),
        scope: GrantScope::Once,
        ..GrantRequest::default()
    };
    p.grant(tap, "human", None).unwrap();
}

#[test]
fn daily_recruit_permit_ledger_persists_and_caps_two_runs() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let mut g = GrantRequest {
        capability: "recruit:start".into(),
        subject: "human".into(),
        scope: GrantScope::Session,
        budget: PolicyBudget {
            count: Some(10),
            cooldown_ms: None,
            ..PolicyBudget::default()
        },
        ..GrantRequest::default()
    };
    g.conditions.allowed_task_types = vec!["RecruitStart".into()];
    p.grant_bound(
        g,
        "human",
        None,
        Some(GrantLeaseBinding {
            lease_holder: "human".into(),
            epoch: 1,
        }),
    )
    .unwrap();
    let mk = |run: &str| PolicyRequest {
        capability: "recruit:start".into(),
        actor: "human".into(),
        source: "task_engine".into(),
        run_id: Some(run.into()),
        task_id: Some(1),
        task_type: Some("RecruitStart".into()),
        cost_units: 0.0,
        lease_holder: Some("human".into()),
        epoch: Some(1),
        ..PolicyRequest::default()
    };
    for run in ["run-a", "run-b"] {
        let (d, t) = p.reserve(&mk(run), None).unwrap();
        assert!(d.allowed, "first two recruit runs allowed: {run}");
        p.commit(t.unwrap());
    }
    // Multiple clicks inside the same run never consume a second permit.
    let (d, t) = p.reserve(&mk("run-a"), None).unwrap();
    assert!(d.allowed, "repeat click in run-a is already covered");
    p.commit(t.unwrap());
    let third = p.reserve(&mk("run-c"), None).unwrap();
    assert!(!third.0.allowed);
    assert_eq!(third.0.reason_code, "policy_budget_exhausted");
    assert!(third.1.is_none());
    // Reload (daemon/agent restart) must retain today's committed daily ledger.
    drop(p);
    let reloaded = PolicyStore::load(dir.path(), true);
    let persisted = serde_json::from_str::<Value>(
        &std::fs::read_to_string(dir.path().join("policy.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        persisted["daily_ledger"]["recruit_permit_runs"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(reloaded.status(10).grants.len(), 0);
}

#[test]
fn daily_mall_credit_ledger_persists_and_caps_100() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let g = GrantRequest {
        capability: "mall:buy_credit".into(),
        subject: "human".into(),
        scope: GrantScope::Session,
        budget: PolicyBudget {
            count: Some(10),
            cooldown_ms: None,
            ..PolicyBudget::default()
        },
        conditions: GrantConditions {
            allowed_task_types: vec!["MallBuyCredit".into()],
            ..GrantConditions::default()
        },
        ..GrantRequest::default()
    };
    p.grant_bound(
        g,
        "human",
        None,
        Some(GrantLeaseBinding {
            lease_holder: "human".into(),
            epoch: 1,
        }),
    )
    .unwrap();
    let mk = |run: &str, cost: f64| PolicyRequest {
        capability: "mall:buy_credit".into(),
        actor: "human".into(),
        source: "task_engine".into(),
        run_id: Some(run.into()),
        task_id: Some(1),
        task_type: Some("MallBuyCredit".into()),
        command_id: Some(format!("cmd-{run}")),
        cost_units: cost,
        resource_kind: Some("credit_points".into()),
        mall_product: Some("聚酸酯".into()),
        mall_currency: Some("CreditPoint".into()),
        lease_holder: Some("human".into()),
        epoch: Some(1),
        ..PolicyRequest::default()
    };
    // Explicit zero-write failure / rollback does not spend daily credit.
    let rolled = p.reserve(&mk("mall-zero", 10.0), None).unwrap();
    assert!(rolled.0.allowed);
    assert!(p.rollback(rolled.1.unwrap()));
    assert_eq!(p.mall_daily_ledger_snapshot().1, 0);
    for run in ["mall-a", "mall-b"] {
        let (d, t) = p.reserve(&mk(run, 50.0), None).unwrap();
        assert!(d.allowed);
        p.commit(t.unwrap());
    }
    let over = p.reserve(&mk("mall-c", 10.0), None).unwrap();
    assert!(!over.0.allowed);
    assert_eq!(over.0.reason_code, "policy_budget_exhausted");
    // Zero price cannot bypass the budget after the cap is reached, nor before it.
    let zero = p.reserve(&mk("mall-zero-price", 0.0), None).unwrap();
    assert!(!zero.0.allowed);
    assert_eq!(zero.0.reason_code, "mall_price_untrusted");
    let persisted = serde_json::from_str::<Value>(
        &std::fs::read_to_string(dir.path().join("policy.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(persisted["daily_ledger"]["mall_credit_spent"], 100);
    let reloaded = PolicyStore::load(dir.path(), true);
    assert_eq!(reloaded.mall_daily_ledger_snapshot().1, 100);
    assert_eq!(reloaded.status(5).grants.len(), 0);
}

#[test]
fn mall_policy_requires_validated_credit_proof_and_dedupes_command_id() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let g = GrantRequest {
        capability: "mall:buy_credit".into(),
        subject: "human".into(),
        scope: GrantScope::Session,
        budget: PolicyBudget {
            count: Some(20),
            ..PolicyBudget::default()
        },
        conditions: GrantConditions {
            allowed_task_types: vec!["MallBuyCredit".into()],
            ..GrantConditions::default()
        },
        ..GrantRequest::default()
    };
    p.grant_bound(
        g,
        "human",
        None,
        Some(GrantLeaseBinding {
            lease_holder: "human".into(),
            epoch: 1,
        }),
    )
    .unwrap();
    let base = |cmd: &str, cost: f64| PolicyRequest {
        capability: "mall:buy_credit".into(),
        actor: "human".into(),
        source: "task_engine".into(),
        run_id: Some(format!("run-{cmd}")),
        task_id: Some(1),
        task_type: Some("MallBuyCredit".into()),
        command_id: Some(cmd.into()),
        cost_units: cost,
        resource_kind: Some("credit_points".into()),
        mall_product: Some("聚酸酯".into()),
        mall_currency: Some("CreditPoint".into()),
        lease_holder: Some("human".into()),
        epoch: Some(1),
        ..PolicyRequest::default()
    };
    let denied = |req: PolicyRequest, code: &str| {
        let (d, t) = p.reserve(&req, None).unwrap();
        assert!(!d.allowed, "expected denial {code}: {d:?}");
        assert_eq!(d.reason_code, code, "{d:?}");
        assert!(t.is_none());
    };
    // Missing cost / zero cost / non-integer / over-limit / untrusted currency/product.
    denied(base("c-zero", 0.0), "mall_price_untrusted");
    denied(base("c-negative", -1.0), "mall_price_untrusted");
    denied(base("c-fraction", 10.5), "mall_price_untrusted");
    denied(base("c-over", 51.0), "mall_price_untrusted");
    let mut req = base("c-missing-price", 0.0);
    req.cost_units = f64::NAN;
    denied(req, "mall_price_untrusted");
    let mut req = base("c-missing-product", 10.0);
    req.mall_product = None;
    denied(req, "mall_product_untrusted");
    let mut req = base("c-paid-product", 10.0);
    req.mall_product = Some("源石".into());
    denied(req, "mall_product_untrusted");
    let mut req = base("c-expedite", 10.0);
    req.mall_product = Some("加急许可".into());
    denied(req, "mall_product_untrusted");
    let mut req = base("c-refresh", 10.0);
    req.mall_product = Some("刷新".into());
    denied(req, "mall_product_untrusted");
    let mut req = base("c-unknown-currency", 10.0);
    req.mall_currency = Some("Orundum".into());
    denied(req, "mall_currency_untrusted");
    let mut req = base("c-unknown-resource", 10.0);
    req.resource_kind = Some("other_resource".into());
    denied(req, "mall_currency_untrusted");
    let mut req = base("c-not-task", 10.0);
    req.source = "agent".into();
    denied(req, "mall_proof_untrusted");
    let mut req = base("c-wrong-task", 10.0);
    req.task_type = Some("FightStart".into());
    denied(req, "mall_proof_untrusted");
    let mut req = base("c-no-cmd", 10.0);
    req.command_id = None;
    denied(req, "mall_proof_untrusted");
    // Valid 30 commits; same command_id cannot charge twice.
    let (d, t) = p.reserve(&base("c-30", 30.0), None).unwrap();
    assert!(d.allowed, "{d:?}");
    assert_eq!(
        p.mall_daily_ledger_snapshot().2,
        30,
        "pending before commit"
    );
    p.commit(t.unwrap());
    assert_eq!(p.mall_daily_ledger_snapshot().1, 30);
    denied(base("c-30", 30.0), "mall_command_id_duplicate");
    assert_eq!(p.mall_daily_ledger_snapshot().1, 30);
    // Pending duplicate is rejected before dispatch can resolve.
    let (d, t) = p.reserve(&base("c-pending", 30.0), None).unwrap();
    assert!(d.allowed, "{d:?}");
    denied(base("c-pending", 30.0), "mall_command_id_duplicate");
    assert!(p.rollback(t.unwrap()));
    assert_eq!(p.mall_daily_ledger_snapshot().1, 30);
    assert_eq!(p.mall_daily_ledger_snapshot().2, 0);
}

#[test]
fn human_mall_auto_allows_multi_item_up_to_200_500_and_blocks_ai_and_non_whitelist() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let g = GrantRequest {
        capability: "mall:buy_credit".into(),
        subject: "human".into(),
        scope: GrantScope::Session,
        budget: PolicyBudget {
            count: Some(10),
            cooldown_ms: None,
            ..PolicyBudget::default()
        },
        conditions: GrantConditions {
            allowed_task_types: vec!["MallAuto".into()],
            ..GrantConditions::default()
        },
        ..GrantRequest::default()
    };
    p.grant_bound(
        g,
        "human",
        None,
        Some(GrantLeaseBinding {
            lease_holder: "human".into(),
            epoch: 1,
        }),
    )
    .unwrap();
    let mk = |cmd: &str, product: &str, cost: f64| PolicyRequest {
        capability: "mall:buy_credit".into(),
        actor: "human".into(),
        source: "task_engine".into(),
        run_id: Some("mall-auto-run-1".into()),
        task_id: Some(1),
        task_type: Some("MallAuto".into()),
        command_id: Some(cmd.into()),
        cost_units: cost,
        resource_kind: Some("credit_points".into()),
        mall_product: Some(product.into()),
        mall_currency: Some("CreditPoint".into()),
        lease_holder: Some("human".into()),
        epoch: Some(1),
        ..PolicyRequest::default()
    };
    // Multiple purchases within one run succeed (200 + 180 + 120 = 500).
    for (cmd, prod, cost) in [
        ("ma-1", "中级作战记录", 200.0),
        ("ma-2", "龙门币", 180.0),
        ("ma-3", "固源岩", 120.0),
    ] {
        let (d, t) = p.reserve(&mk(cmd, prod, cost), None).unwrap();
        assert!(d.allowed, "{cmd} {prod} should allow: {d:?}");
        p.commit(t.unwrap());
    }
    assert_eq!(p.mall_daily_ledger_snapshot().1, 500);
    // Duplicate command_id rejected.
    let dup = p.reserve(&mk("ma-1", "固源岩", 20.0), None).unwrap();
    assert!(!dup.0.allowed);
    assert_eq!(dup.0.reason_code, "mall_command_id_duplicate");
    // Daily cap > 500 rejected.
    let over_daily = p.reserve(&mk("ma-4", "糖", 10.0), None).unwrap();
    assert!(!over_daily.0.allowed);
    assert_eq!(over_daily.0.reason_code, "policy_budget_exhausted");
    // Unit price > 200 rejected (before daily cap).
    let dir2 = tempfile::tempdir().unwrap();
    let p2 = PolicyStore::load(dir2.path(), true);
    let g2 = GrantRequest {
        capability: "mall:buy_credit".into(),
        subject: "human".into(),
        scope: GrantScope::Session,
        budget: PolicyBudget {
            count: Some(5),
            cooldown_ms: None,
            ..PolicyBudget::default()
        },
        conditions: GrantConditions {
            allowed_task_types: vec!["MallAuto".into()],
            ..GrantConditions::default()
        },
        ..GrantRequest::default()
    };
    p2.grant_bound(
        g2,
        "human",
        None,
        Some(GrantLeaseBinding {
            lease_holder: "human".into(),
            epoch: 1,
        }),
    )
    .unwrap();
    let over_unit = p2.reserve(&mk("u-over", "糖", 201.0), None).unwrap();
    assert!(!over_unit.0.allowed);
    assert_eq!(over_unit.0.reason_code, "mall_price_untrusted");
    let non_wl = p2.reserve(&mk("u-exp", "加急许可", 50.0), None).unwrap();
    assert!(!non_wl.0.allowed);
    assert_eq!(non_wl.0.reason_code, "mall_product_untrusted");
    let mut ai_req = mk("u-ai", "糖", 50.0);
    ai_req.actor = "ai".into();
    ai_req.actor_kind = Some("ai".into());
    ai_req.lease_holder = Some("ai".into());
    let ai_denied = p2.reserve(&ai_req, None).unwrap();
    assert!(!ai_denied.0.allowed);
    assert_eq!(ai_denied.0.reason_code, "mall_proof_untrusted");
}

#[test]
fn multi_run_fight_grant_requires_flag_metadata_and_dedupes_by_grant_run() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let binding = GrantLeaseBinding {
        lease_holder: "ai".into(),
        epoch: 7,
    };
    let g = GrantRequest {
        capability: "fight:start".into(),
        subject: "ai".into(),
        scope: GrantScope::TimeWindow,
        ttl_seconds: Some(300),
        budget: PolicyBudget {
            count: Some(3),
            ..PolicyBudget::default()
        },
        plan_id: Some("plan-a".into()),
        plan_hash: Some("hash-a".into()),
        max_runs: Some(3),
        sanity_cost: Some(6),
        sanity_floor: Some(20),
        stage: Some("1-7".into()),
        ..GrantRequest::default()
    };
    let code =
        |e: maa_types::error::MaaError| e.context["reason_code"].as_str().unwrap_or("").to_string();
    // Independent multi-run opt-in is off by default.
    let off = p
        .grant_bound(g.clone(), "human", None, Some(binding.clone()))
        .unwrap_err();
    assert_eq!(code(off), "multi_run_disabled");
    p.set_allow_ai_multi_run(true);
    // Missing/incorrect metadata fails closed.
    let mut missing = g.clone();
    missing.plan_id = None;
    assert_eq!(
        code(
            p.grant_bound(missing, "human", None, Some(binding.clone()))
                .unwrap_err()
        ),
        "multi_run_metadata_required"
    );
    let mut wrong_stage = g.clone();
    wrong_stage.stage = Some("1-8".into());
    assert_eq!(
        code(
            p.grant_bound(wrong_stage, "human", None, Some(binding.clone()))
                .unwrap_err()
        ),
        "multi_run_metadata_required"
    );
    let mut too_many = g.clone();
    too_many.budget.count = Some(6);
    too_many.max_runs = Some(6);
    assert_eq!(
        code(
            p.grant_bound(too_many, "human", None, Some(binding.clone()))
                .unwrap_err()
        ),
        "invalid_budget"
    );
    let mut other_cap = g.clone();
    other_cap.capability = "recruit:start".into();
    assert_eq!(
        code(
            p.grant_bound(other_cap, "human", None, Some(binding.clone()))
                .unwrap_err()
        ),
        "invalid_capability"
    );
    // AI cannot self-grant, including multi-run.
    assert!(p
        .grant_bound(g.clone(), "ai", None, Some(binding.clone()))
        .is_err());
    let created = p
        .grant_bound(g.clone(), "human", None, Some(binding.clone()))
        .unwrap();
    assert_eq!(created.budget.count, Some(3));
    assert_eq!(created.plan_id.as_deref(), Some("plan-a"));
    let mk = |run: &str, task_id: i32, epoch: u64, holder: &str| PolicyRequest {
        capability: "fight:start".into(),
        actor: "ai".into(),
        source: "task_engine".into(),
        run_id: Some(run.into()),
        task_id: Some(task_id),
        task_type: Some("FightStart".into()),
        lease_holder: Some(holder.into()),
        epoch: Some(epoch),
        resource_kind: Some("fight_run".into()),
        fight_phase: Some("start".into()),
        plan_id: Some("plan-a".into()),
        plan_hash: Some("hash-a".into()),
        stage: Some("1-7".into()),
        sanity_cost: Some(6),
        sanity_floor: Some(20),
        sanity_current: Some(30),
        checkpoint_run_id: Some(format!("cp-{run}")),
        ..PolicyRequest::default()
    };
    let cp = |run: &str, epoch: u64, current: u32| {
        p.record_sanity_checkpoint(
            &format!("cp-{run}"),
            "plan-a",
            "hash-a",
            current,
            "ai",
            epoch,
        );
    };
    // Same run with a different task_id must not charge a second count AND must be denied:
    // one grant+run permits at most one effective phase=start.
    cp("run-1", 7, 30);
    let (d1, t1) = p.reserve(&mk("run-1", 1, 7, "ai"), None).unwrap();
    assert!(d1.allowed);
    p.commit(t1.unwrap());
    let (d1b, t1b) = p.reserve(&mk("run-1", 99, 7, "ai"), None).unwrap();
    assert!(!d1b.allowed);
    assert_eq!(d1b.reason_code, "fight_run_already_started");
    assert!(t1b.is_none());
    // Rollback of a zero-write failure does not spend a run.
    cp("run-zero", 7, 30);
    let (dr, tr) = p.reserve(&mk("run-zero", 2, 7, "ai"), None).unwrap();
    assert!(dr.allowed);
    assert!(p.rollback(tr.unwrap()));
    // Different runs each charge one, up to N=3.
    for run in ["run-2", "run-3"] {
        cp(run, 7, 30);
        let (d, t) = p.reserve(&mk(run, 1, 7, "ai"), None).unwrap();
        assert!(d.allowed, "{run}: {}", d.reason_code);
        p.commit(t.unwrap());
    }
    cp("run-4", 7, 30);
    let (over, ot) = p.reserve(&mk("run-4", 1, 7, "ai"), None).unwrap();
    assert!(!over.allowed);
    assert_eq!(over.reason_code, "policy_budget_exhausted");
    assert!(ot.is_none());
    // Old epoch / human holder cannot use it.
    cp("run-5", 7, 30);
    let mut bad_epoch = mk("run-5", 1, 6, "ai");
    bad_epoch.checkpoint_run_id = Some("cp-run-5".into());
    let mut bad_holder = mk("run-5", 1, 7, "human");
    bad_holder.checkpoint_run_id = Some("cp-run-5".into());
    for bad in [bad_epoch, bad_holder] {
        let d = p.authorize(&bad);
        assert!(!d.allowed, "{}", d.reason_code);
    }
    let st = p.status(10);
    assert_eq!(st.remaining[&created.id].count, Some(0));
    // Revoke and kill switch immediately invalidate remaining authorization.
    p.revoke(&created.id, "human").unwrap();
    cp("run-6", 7, 30);
    assert!(!p.authorize(&mk("run-6", 1, 7, "ai")).allowed);
    let g2 = g.clone();
    let created2 = p.grant_bound(g2, "human", None, Some(binding)).unwrap();
    cp("run-7", 7, 30);
    assert!(p.authorize(&mk("run-7", 1, 7, "ai")).allowed);
    p.on_kill_switch();
    cp("run-8", 7, 30);
    let after = p.authorize(&mk("run-8", 1, 7, "ai"));
    assert!(!after.allowed);
    let row = p
        .status(10)
        .grants
        .into_iter()
        .find(|x| x.id == created2.id)
        .unwrap();
    assert!(row.revoked);
}

#[test]
fn persist_refuses_to_overwrite_corrupt_policy_file() {
    let dir = tempfile::tempdir().unwrap();
    let policy_path = dir.path().join("policy.json");
    let corrupt_bytes = b"{ corrupt json";
    std::fs::write(&policy_path, corrupt_bytes).unwrap();

    let p = PolicyStore::load(dir.path(), true);
    // Attempting a Persistent grant must fail with policy_state_untrusted and never overwrite disk.
    let err = p
        .grant(
            GrantRequest {
                capability: "award:inspect".into(),
                subject: "human".into(),
                scope: GrantScope::Persistent,
                budget: PolicyBudget {
                    count: Some(1),
                    ..PolicyBudget::default()
                },
                ..GrantRequest::default()
            },
            "human",
            None,
        )
        .unwrap_err();
    assert_eq!(err.context["reason_code"], "policy_state_untrusted");
    assert_eq!(std::fs::read(&policy_path).unwrap(), corrupt_bytes);

    // Even after calling kill_switch, disk stays untouched.
    p.on_kill_switch();
    assert_eq!(std::fs::read(&policy_path).unwrap(), corrupt_bytes);

    // Reloading after restart must still fail closed on consuming reservations.
    let reloaded = PolicyStore::load(dir.path(), true);
    let _g = reloaded
        .grant_bound(
            GrantRequest {
                capability: "mall:buy_credit".into(),
                subject: "human".into(),
                scope: GrantScope::Session,
                budget: PolicyBudget {
                    count: Some(1),
                    ..PolicyBudget::default()
                },
                ..GrantRequest::default()
            },
            "human",
            None,
            Some(GrantLeaseBinding {
                lease_holder: "human".into(),
                epoch: 1,
            }),
        )
        .unwrap();
    let (dec, ticket) = reloaded
        .reserve(
            &PolicyRequest {
                capability: "mall:buy_credit".into(),
                actor: "human".into(),
                source: "task_engine".into(),
                run_id: Some("r1".into()),
                task_id: Some(1),
                task_type: Some("MallBuyCredit".into()),
                command_id: Some("c1".into()),
                cost_units: 10.0,
                resource_kind: Some("credit_points".into()),
                mall_product: Some("聚酸酯".into()),
                mall_currency: Some("CreditPoint".into()),
                lease_holder: Some("human".into()),
                epoch: Some(1),
                ..PolicyRequest::default()
            },
            None,
        )
        .unwrap();
    assert!(!dec.allowed);
    assert_eq!(dec.reason_code, "mall_state_untrusted");
    assert!(ticket.is_none());
}

#[test]
fn ai_consuming_grant_cannot_bypass_count_cap_with_daily_limit_or_cost_units() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let binding = GrantLeaseBinding {
        lease_holder: "ai".into(),
        epoch: 3,
    };
    let req_daily = GrantRequest {
        capability: "fight:start".into(),
        subject: "ai".into(),
        scope: GrantScope::Session,
        budget: PolicyBudget {
            count: None,
            daily_limit: Some(50),
            cost_units: None,
            ..PolicyBudget::default()
        },
        ..GrantRequest::default()
    };
    let err = p
        .grant_bound(req_daily, "human", None, Some(binding.clone()))
        .unwrap_err();
    assert_eq!(err.context["reason_code"], "invalid_budget");

    let req_cost = GrantRequest {
        capability: "fight:start".into(),
        subject: "ai".into(),
        scope: GrantScope::TimeWindow,
        ttl_seconds: Some(300),
        budget: PolicyBudget {
            count: None,
            daily_limit: None,
            cost_units: Some(100.0),
            ..PolicyBudget::default()
        },
        ..GrantRequest::default()
    };
    let err = p
        .grant_bound(req_cost, "human", None, Some(binding.clone()))
        .unwrap_err();
    assert_eq!(err.context["reason_code"], "invalid_budget");

    // Once scope still normalizes budget.count to Some(1).
    let once_grant = p
        .grant_bound(
            GrantRequest {
                capability: "fight:start".into(),
                subject: "ai".into(),
                scope: GrantScope::Once,
                budget: PolicyBudget::default(),
                plan_id: Some("plan-once".into()),
                plan_hash: Some("hash-once".into()),
                stage: Some("1-7".into()),
                sanity_cost: Some(6),
                sanity_floor: Some(20),
                ..GrantRequest::default()
            },
            "human",
            None,
            Some(binding),
        )
        .unwrap();
    assert_eq!(once_grant.budget.count, Some(1));
}

#[test]
fn stale_day_reservation_commit_and_rollback_do_not_wipe_newer_daily_ledger() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let binding = GrantLeaseBinding {
        lease_holder: "human".into(),
        epoch: 1,
    };
    p.grant_bound(
        GrantRequest {
            capability: "mall:buy_credit".into(),
            subject: "human".into(),
            scope: GrantScope::Session,
            budget: PolicyBudget {
                count: Some(5),
                ..PolicyBudget::default()
            },
            ..GrantRequest::default()
        },
        "human",
        None,
        Some(binding),
    )
    .unwrap();

    let day1 = DateTime::parse_from_rfc3339("2026-12-25T23:59:50Z")
        .unwrap()
        .with_timezone(&Utc);
    let day2 = DateTime::parse_from_rfc3339("2026-12-26T00:00:10Z")
        .unwrap()
        .with_timezone(&Utc);
    let mall_req = |run_id: &str, cmd_id: &str, price: u64| PolicyRequest {
        capability: "mall:buy_credit".into(),
        actor: "human".into(),
        source: "task_engine".into(),
        run_id: Some(run_id.into()),
        task_id: Some(1),
        task_type: Some("MallBuyCredit".into()),
        command_id: Some(cmd_id.into()),
        cost_units: price as f64,
        resource_kind: Some("credit_points".into()),
        mall_product: Some("聚酸酯".into()),
        mall_currency: Some("CreditPoint".into()),
        lease_holder: Some("human".into()),
        epoch: Some(1),
        ..PolicyRequest::default()
    };

    // Reserve two Day-1 purchases before UTC midnight.
    let (d1a, t1a) = p
        .reserve_at(&mall_req("r-d1-a", "c-d1-a", 30), None, day1)
        .unwrap();
    assert!(d1a.allowed);
    let (d1b, t1b) = p
        .reserve_at(&mall_req("r-d1-b", "c-d1-b", 20), None, day1)
        .unwrap();
    assert!(d1b.allowed);

    // Cross UTC midnight and complete a Day-2 purchase of 40 credits.
    let (d2, t2) = p
        .reserve_at(&mall_req("r-d2", "c-d2", 40), None, day2)
        .unwrap();
    assert!(d2.allowed);
    assert!(p.commit(t2.unwrap()).is_some());
    assert_eq!(p.mall_daily_ledger_snapshot(), ("2026-12-26".into(), 40, 0));

    // Late Day-1 commit and rollback must not rewind the date or clear Day-2 spend.
    assert!(p.commit(t1a.unwrap()).is_some());
    assert_eq!(p.mall_daily_ledger_snapshot(), ("2026-12-26".into(), 40, 0));
    assert!(p.rollback(t1b.unwrap()));
    assert_eq!(p.mall_daily_ledger_snapshot(), ("2026-12-26".into(), 40, 0));
}

#[test]
fn check_grant_budget_large_cooldown_does_not_wrap_to_bypass() {
    let now = Utc::now();
    let day = day_key(now);
    let g = AutoGrant {
        id: "g-cool".into(),
        capability: "input:tap".into(),
        effect: GrantEffect::AutoAllow,
        subject: "human".into(),
        scope: GrantScope::Session,
        budget: PolicyBudget {
            count: Some(10),
            cooldown_ms: Some(u64::MAX),
            ..PolicyBudget::default()
        },
        conditions: GrantConditions::default(),
        authorized_by: "human".into(),
        source: "human_rpc".into(),
        reason: "test".into(),
        created_at: now.to_rfc3339(),
        expires_at: None,
        run_id: None,
        lease_holder: None,
        epoch: None,
        profile_id: None,
        used_count: 1,
        used_cost_units: 0.0,
        daily_used: BTreeMap::new(),
        last_used_at: Some((now - Duration::seconds(1)).to_rfc3339()),
        revoked: false,
        plan_id: None,
        plan_hash: None,
        max_runs: None,
        sanity_cost: None,
        sanity_floor: None,
        stage: None,
    };
    let totals = ReservationTotals::default();
    let err = check_grant_budget(&g, &req("human"), now, &day, &totals).unwrap_err();
    assert_eq!(err.0, "policy_cooldown");
}

#[test]
fn check_grant_budget_rejects_nan_inf_and_negative_cost_units() {
    let now = Utc::now();
    let day = day_key(now);
    let g = AutoGrant {
        id: "g-cost".into(),
        capability: "input:tap".into(),
        effect: GrantEffect::AutoAllow,
        subject: "human".into(),
        scope: GrantScope::Session,
        budget: PolicyBudget {
            count: Some(10),
            cost_units: Some(10.0),
            ..PolicyBudget::default()
        },
        conditions: GrantConditions::default(),
        authorized_by: "human".into(),
        source: "human_rpc".into(),
        reason: "test".into(),
        created_at: now.to_rfc3339(),
        expires_at: None,
        run_id: None,
        lease_holder: None,
        epoch: None,
        profile_id: None,
        used_count: 0,
        used_cost_units: 0.0,
        daily_used: BTreeMap::new(),
        last_used_at: None,
        revoked: false,
        plan_id: None,
        plan_hash: None,
        max_runs: None,
        sanity_cost: None,
        sanity_floor: None,
        stage: None,
    };
    let totals = ReservationTotals::default();
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.01, -5.0] {
        let mut r = req("human");
        r.cost_units = bad;
        let err = check_grant_budget(&g, &r, now, &day, &totals).unwrap_err();
        assert_eq!(err.0, "policy_condition_failed", "cost_units={bad:?}");
    }
}

#[test]
fn audit_ids_stay_strictly_unique_across_revoke_event_and_reserve() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let g = p.grant(grant(GrantScope::Session), "human", None).unwrap();
    let revoked = p.revoke(&g.id, "human").unwrap();
    let revoke_id = revoked["audit_id"].as_u64().unwrap();
    p.record_event(
        "control:test",
        "human",
        "info",
        "test_event",
        "event between revoke and reserve",
        None,
        Some("human"),
        None,
        None,
        PolicyRemaining::default(),
    );
    let (d, _) = p.reserve(&req("human"), None).unwrap();
    let ids: Vec<u64> = p.status(10).recent_audit.iter().map(|a| a.id).collect();
    let unique: std::collections::BTreeSet<u64> = ids.iter().copied().collect();
    assert_eq!(ids.len(), unique.len(), "duplicate audit ids: {ids:?}");
    assert!(d.audit_id > revoke_id);
}

#[test]
fn grant_bound_rolls_back_in_memory_persistent_grant_when_persist_fails() {
    let dir = tempfile::tempdir().unwrap();
    // Force atomic rename in persist() to fail by creating a directory at policy.json.
    std::fs::create_dir(dir.path().join("policy.json")).unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let err = p.grant(grant(GrantScope::Persistent), "human", None);
    assert!(err.is_err());
    assert!(
        p.status(10).grants.is_empty(),
        "failed persistent grant must not remain in memory as a ghost grant"
    );
    assert_eq!(
        p.authorize(&req("human")).reason_code,
        "policy_approval_required"
    );
}

#[test]
fn commit_and_rollback_record_audit_event_when_persist_fails() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let mut g = grant(GrantScope::Persistent);
    g.budget.cooldown_ms = None;
    g.budget.count = Some(5);
    p.grant(g, "human", None).unwrap();
    let (_d, t1) = p.reserve(&req("human"), None).unwrap();
    // Corrupt policy.json path into a directory so commit's persist fails.
    std::fs::remove_file(dir.path().join("policy.json")).unwrap();
    std::fs::create_dir(dir.path().join("policy.json")).unwrap();
    let committed = p.commit_detailed(t1.unwrap());
    assert!(committed.is_some());
    assert!(
        p.status(20)
            .recent_audit
            .iter()
            .any(|a| a.reason_code == "policy_persist_failed"),
        "commit persist failure must be audited instead of silently dropped"
    );

    // Also verify rollback_detailed audits persist failure on a mall reservation.
    let dir2 = tempfile::tempdir().unwrap();
    let p2 = PolicyStore::load(dir2.path(), true);
    let mall_g = GrantRequest {
        capability: "mall:buy_credit".into(),
        subject: "human".into(),
        scope: GrantScope::Session,
        budget: PolicyBudget {
            count: Some(5),
            ..PolicyBudget::default()
        },
        ..GrantRequest::default()
    };
    p2.grant_bound(
        mall_g,
        "human",
        None,
        Some(GrantLeaseBinding {
            lease_holder: "human".into(),
            epoch: 1,
        }),
    )
    .unwrap();
    let mall_r = PolicyRequest {
        capability: "mall:buy_credit".into(),
        actor: "human".into(),
        source: "task_engine".into(),
        run_id: Some("rb-persist-run".into()),
        task_id: Some(1),
        task_type: Some("MallBuyCredit".into()),
        command_id: Some("rb-persist-cmd".into()),
        cost_units: 10.0,
        resource_kind: Some("credit_points".into()),
        mall_product: Some("聚酸酯".into()),
        mall_currency: Some("CreditPoint".into()),
        lease_holder: Some("human".into()),
        epoch: Some(1),
        ..PolicyRequest::default()
    };
    let (_d, t2) = p2.reserve(&mall_r, None).unwrap();
    std::fs::remove_file(dir2.path().join("policy.json")).unwrap();
    std::fs::create_dir(dir2.path().join("policy.json")).unwrap();
    assert!(p2.rollback_detailed(t2.unwrap()).is_some());
    assert!(
        p2.status(20)
            .recent_audit
            .iter()
            .any(|a| a.reason_code == "policy_persist_failed"),
        "rollback persist failure must be audited instead of silently dropped"
    );
}

#[test]
fn in_memory_tables_stay_bounded_on_long_runs() {
    let dir = tempfile::tempdir().unwrap();
    let p = PolicyStore::load(dir.path(), true);
    let now = Utc::now();
    // 1. Checkpoints are capped at MAX_CHECKPOINTS.
    for i in 0..(MAX_CHECKPOINTS + 50) {
        p.record_sanity_checkpoint_at(
            &format!("cp-{i}"),
            "plan-a",
            "hash-a",
            30,
            "ai",
            1,
            now + Duration::milliseconds(i as i64),
        );
    }
    assert!(p.inner.lock().unwrap().checkpoints.len() <= MAX_CHECKPOINTS);

    // 2. Revoked grants are pruned past MAX_GRANTS_TOTAL.
    for _ in 0..(MAX_GRANTS_TOTAL + 20) {
        let g = p.grant(grant(GrantScope::Session), "human", None).unwrap();
        p.revoke(&g.id, "human").unwrap();
    }
    assert!(p.inner.lock().unwrap().grants.len() <= MAX_GRANTS_TOTAL);

    // 3. Builtin usage map stays bounded on prune.
    {
        let mut inner = p.inner.lock().unwrap();
        for i in 0..(MAX_BUILTIN_USAGE_KEYS + 100) {
            inner
                .builtin_usage
                .insert(format!("2020-1-1|read|human|{i}"), 1);
        }
        prune_builtin_usage(&mut inner, &day_key(now));
        assert!(inner.builtin_usage.len() <= MAX_BUILTIN_USAGE_KEYS);
    }

    // 4. run_authorizations removes entries for revoked grants.
    {
        let mut inner = p.inner.lock().unwrap();
        inner.run_authorizations.insert(
            "grant-nonexistent".into(),
            vec![RunBindingKey {
                grant_id: "grant-nonexistent".into(),
                run_id: "r1".into(),
            }],
        );
        prune_run_authorizations(&mut inner);
        assert!(!inner.run_authorizations.contains_key("grant-nonexistent"));
    }
}

#[test]
fn persist_is_noop_when_retain_persistent_is_false() {
    let dir = tempfile::tempdir().unwrap();
    let policy_path = dir.path().join("policy.json");
    let sentinel = br#"{"schema_version":1,"persist_revision":999,"grants":[]}"#;
    std::fs::write(&policy_path, sentinel).unwrap();

    let p = PolicyStore::load(dir.path(), false);
    p.grant(grant(GrantScope::Persistent), "human", None)
        .unwrap();
    p.on_kill_switch();

    assert_eq!(
        std::fs::read(&policy_path).unwrap(),
        sentinel,
        "retain_persistent=false must never overwrite policy.json on disk"
    );
}

#[test]
fn scope_matches_time_window_fails_closed_when_expiry_missing_or_invalid() {
    let now = Utc::now();
    let base = |expires_at: Option<String>| AutoGrant {
        id: "g-tw".into(),
        capability: "input:tap".into(),
        effect: GrantEffect::AutoAllow,
        subject: "human".into(),
        scope: GrantScope::TimeWindow,
        budget: PolicyBudget::default(),
        conditions: GrantConditions::default(),
        authorized_by: "human".into(),
        source: "human_rpc".into(),
        reason: "test".into(),
        created_at: now.to_rfc3339(),
        expires_at,
        run_id: None,
        lease_holder: None,
        epoch: None,
        profile_id: None,
        used_count: 0,
        used_cost_units: 0.0,
        daily_used: BTreeMap::new(),
        last_used_at: None,
        revoked: false,
        plan_id: None,
        plan_hash: None,
        max_runs: None,
        sanity_cost: None,
        sanity_floor: None,
        stage: None,
    };
    assert!(!scope_matches(&base(None), &req("human"), now));
    assert!(!scope_matches(
        &base(Some("not-a-timestamp".into())),
        &req("human"),
        now
    ));
    assert!(!scope_matches(
        &base(Some((now - Duration::seconds(1)).to_rfc3339())),
        &req("human"),
        now
    ));
    assert!(scope_matches(
        &base(Some((now + Duration::seconds(60)).to_rfc3339())),
        &req("human"),
        now
    ));
}
