use maa_types::trace::{Diagnostic, NodeTrace, RunSummary};
use std::collections::VecDeque;

/// The stream stays append-only. Link an immediately observed successor back to its
/// dispatch, recording evidence on the new event only without manufacturing extra controller reads.
pub(crate) fn correlate(prev: &NodeTrace, cur: &mut NodeTrace) {
    if prev.run_id != cur.run_id || prev.frame_id == cur.frame_id || cur.frame_id.is_empty() {
        return;
    }
    let (Some(p), Some(c)) = (&prev.stages, &mut cur.stages) else {
        return;
    };
    if p.dispatch_status != "accepted" {
        return;
    }
    c.follows_dispatch = Some(prev.seq);
    if prev.node != cur.node
        && prev.decision.next.as_ref() == Some(&cur.node)
        && cur.observation.result.matched
        && matches!(
            cur.observation.algorithm.as_str(),
            "MatchTemplate" | "OcrDetect"
        )
    {
        c.verifies_seq = Some(prev.seq);
    }
}

/// Single source of truth for identifying the first failing trace row shared by
/// `diagnosis::summarize` and `failure::failure_report`.
pub(crate) fn is_failure_trace(t: &NodeTrace) -> bool {
    t.decision.outcome == "error"
        || t.decision.outcome == "blocked_node"
        || t.decision.reason_code == "blocked_node"
        || t.action.as_ref().is_some_and(|a| !a.ok)
        || (matches!(
            t.decision.reason_code.as_str(),
            "timeout_no_next_matched" | "max_times_exceeded" | "timeout"
        ) && t.decision.next.is_none())
}

/// Independent of the requested page, so a limit=1 query still diagnoses the full retained run.
pub(crate) fn summarize(s: &RunSummary, ring: &VecDeque<NodeTrace>) -> Diagnostic {
    let mut count = 0;
    let mut good = None;
    let mut first = None;
    let mut last = None;
    let mut device = None;
    for t in ring.iter().filter(|t| t.run_id == s.run_id) {
        count += 1;
        last = Some(t);
        if t.decision.outcome == "matched" && t.action.as_ref().is_none_or(|a| a.ok) {
            good = Some(t)
        }
        if is_failure_trace(t) {
            first.get_or_insert(t);
        }
        if t.stages
            .as_ref()
            .is_some_and(|v| v.dispatch_status != "not_sent")
        {
            device = Some(t)
        }
    }
    let failed = s.status == "failed";
    let truncated = count < s.trace_count;
    let focus = first.or(last);
    let action = device.and_then(|t| {
        let mut a = t.stages.clone()?;
        if let Some(after) = ring.iter().find(|row| {
            row.run_id == t.run_id
                && row
                    .stages
                    .as_ref()
                    .is_some_and(|v| v.follows_dispatch == Some(t.seq))
        }) {
            a.post_frame_id = Some(after.frame_id.clone());
            if after
                .stages
                .as_ref()
                .is_some_and(|v| v.verifies_seq == Some(t.seq))
            {
                a.verification = "verified".into();
            }
        }
        Some(a)
    });
    let uncertain =
        action.as_ref().is_some_and(|a| a.verification == "unknown") || s.status == "stopped";
    let reason = first
        .map(|t| t.decision.reason_code.clone())
        .or_else(|| s.failed_reason_code.clone());
    let recovery = if s.error.as_ref().is_some_and(|e| e.category == "device") {
        "Check connection; reconnect if needed and capture a fresh frame before retrying"
    } else if uncertain {
        "Inspect core.status and recapture; do not replay clicks"
    } else if failed {
        "Inspect frame.get, candidate thresholds and resource version"
    } else {
        "No automatic retry"
    };
    Diagnostic {
        last_successful_node: good.map(|t| t.node.clone()),
        first_failed_node: first
            .map(|t| t.node.clone())
            .or_else(|| s.failed_node.clone()),
        failure_seq: first.map(|t| t.seq),
        reason_code: reason,
        evidence: first
            .map(|t| t.decision.reason.clone())
            .or_else(|| s.error.as_ref().map(|e| e.message.clone())),
        candidates: focus
            .map(|t| t.decision.candidates.clone())
            .unwrap_or_default(),
        branch_reason: focus.map(|t| t.decision.reason.clone()),
        last_device_action: action,
        last_device_node: device.map(|t| t.node.clone()),
        recovery: recovery.into(),
        evidence_missing: truncated
            || uncertain
            || count == 0
            || (failed && first.is_none())
            || focus.is_some_and(|t| t.frame_id.is_empty()),
        history_truncated: truncated,
    }
}
