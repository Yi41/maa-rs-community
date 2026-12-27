use crate::diagnosis;
use maa_types::trace::{FailureReport, NodeTrace, RunSummary};
use std::collections::VecDeque;

/// Human-oriented failure classification built from the same trace rows returned by RPC.
/// It never upgrades `unknown` to success and never infers an unsent device action.
pub fn failure_report(summary: &RunSummary, rows: &VecDeque<NodeTrace>) -> FailureReport {
    let d = diagnosis::summarize(summary, rows);
    let failed = rows
        .iter()
        .find(|t| t.run_id == summary.run_id && diagnosis::is_failure_trace(t));
    let last = rows.iter().rev().find(|t| t.run_id == summary.run_id);
    let reason = summary
        .failed_reason_code
        .as_deref()
        .or(summary.reason.as_deref())
        .unwrap_or("");
    let error_text = summary
        .error
        .as_ref()
        .map(|e| e.message.as_str())
        .unwrap_or("");
    let combined = format!(
        "{reason} {error_text} {}",
        failed
            .map(|f| f.decision.reason_code.as_str())
            .unwrap_or("")
    );
    let lower = combined.to_ascii_lowercase();
    let unknown_action = rows.iter().any(|t| {
        t.run_id == summary.run_id
            && t.action.as_ref().and_then(|a| a.dispatch_status.as_deref()) == Some("unknown")
    });
    let category = if summary.status != "failed" && !unknown_action {
        "none"
    } else if unknown_action {
        "action_unknown"
    } else if lower.contains("blocked_node") {
        "popup_or_unknown_surface"
    } else if lower.contains("policy")
        || lower.contains("lease")
        || lower.contains("epoch")
        || lower.contains("write_denied")
        || lower.contains("permission")
    {
        "permission_or_policy"
    } else if lower.contains("adb")
        || lower.contains("not_connected")
        || lower.contains("deviceerror")
        || lower.contains("device is not connected")
        || lower.contains("offline")
    {
        "adb_disconnected"
    } else if lower.contains("resolution")
        || lower.contains("1280")
        || lower.contains("capture")
        || lower.contains("screenshot")
        || lower.contains("dimension")
    {
        "capture_or_resolution"
    } else if summary.last_action.as_ref().is_some_and(|a| !a.ok)
        || d.last_device_action.as_ref().is_some_and(|a| {
            a.dispatch_status == "failed"
                || (a.dispatch_status == "accepted"
                    && a.verification == "unknown"
                    && lower.contains("unknown"))
        })
    {
        "action_unknown"
    } else if lower.contains("ocr")
        || lower.contains("score")
        || lower.contains("template")
        || lower.contains("candidate")
        || lower.contains("recognition")
    {
        "recognition_mismatch"
    } else if lower.contains("popup")
        || lower.contains("unknown_surface")
        || lower.contains("blocked_node")
        || lower.contains("timeout_no_next")
        || lower.contains("no_next")
        || lower.contains("announcement")
        || lower.contains("login")
        || lower.contains("update")
    {
        "popup_or_unknown_surface"
    } else {
        "other"
    };
    let (summary_text, recovery) = match category {
        "none" => (
            "运行未失败；无需恢复动作".to_string(),
            "无需处理".to_string(),
        ),
        "adb_disconnected" => (
            "设备连接中断，不能把后续动作视为成功".into(),
            "确认模拟器与 ADB 后人工重连，重新截图核对；不要重放点击".into(),
        ),
        "capture_or_resolution" => (
            "截图或分辨率异常，识别证据不足".into(),
            "恢复 1280×720 与 ADB 截图后重新抓取诊断帧".into(),
        ),
        "permission_or_policy" => (
            "权限、租约或 Policy 拒绝了操作；动作未获放行".into(),
            "查看 policy.status/控制权；由人类按 scope+budget 批准或撤销拒绝规则".into(),
        ),
        "recognition_mismatch" => (
            "模板/OCR 未满足阈值，候选节点被淘汰".into(),
            "检查 ROI、分数、OCR 文本与资源版本，不要盲目重试".into(),
        ),
        "popup_or_unknown_surface" => (
            "弹窗或未知界面使后继闭包无法确认".into(),
            "人工处理公告/更新/登录界面；本程序不会自动更新、重启或切号".into(),
        ),
        "action_unknown" => (
            "动作已尝试但下发/验证失败或结果 unknown".into(),
            "重新截图核验实际界面；不要将 unknown 当成功，也不要重复消耗动作".into(),
        ),
        _ => (
            "运行失败，现有证据不能归入更具体类别".into(),
            "导出脱敏诊断包并检查 trace.jsonl 与日志".into(),
        ),
    };
    let observation = failed.map(|f| &f.observation);
    let evidence = observation
        .map(|o| {
            format!(
                "roi={:?} score={:?} threshold={:?} ocr={:?} candidates={} error={:?}",
                o.roi,
                o.result.score,
                o.result.threshold,
                o.result.ocr.as_ref().map(|x| x.text.as_str()),
                o.result.alternatives.len(),
                o.result.error
            )
        })
        .unwrap_or_else(|| {
            d.evidence
                .clone()
                .unwrap_or_else(|| "no observation evidence".into())
        });
    FailureReport {
        category: category.into(),
        summary: summary_text,
        last_successful_node: d.last_successful_node,
        first_failed_node: d.first_failed_node,
        evidence,
        roi: observation.and_then(|o| o.roi),
        score: observation.and_then(|o| o.result.score),
        ocr_text: observation.and_then(|o| o.result.ocr.as_ref().map(|x| x.text.clone())),
        candidates: d.candidates,
        dispatch_status: d
            .last_device_action
            .as_ref()
            .map(|a| a.dispatch_status.clone()),
        verification: d
            .last_device_action
            .as_ref()
            .map(|a| a.verification.clone()),
        action_outcome: last
            .and_then(|t| t.stages.as_ref())
            .map(|s| format!("{}/{}", s.dispatch_status, s.verification))
            .unwrap_or_else(|| "not_sent/not_applicable".into()),
        device_state: None,
        control_state: None,
        policy_state: None,
        suggested_action: recovery,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use maa_types::trace::TraceQueryResult;
    use serde_json::json;

    fn fixture() -> TraceQueryResult {
        serde_json::from_str(include_str!(
            "../../../testdata/fault_runs/startup_fail_trace.json"
        ))
        .unwrap()
    }

    #[test]
    fn old_fixture_is_backward_compatible_and_failure_is_classified() {
        let parsed = fixture();
        assert!(
            parsed.failure.is_none(),
            "pre-P0-B trace.query fixture must keep deserializing"
        );
        let rows: VecDeque<NodeTrace> = parsed.traces.iter().cloned().collect();
        let summary = parsed.run_summary.as_ref().unwrap();
        let report = failure_report(summary, &rows);
        assert_eq!(report.category, "action_unknown");
        assert_eq!(report.first_failed_node.as_deref(), Some("NextNode"));
        assert!(
            report.evidence.contains("roi=") || report.evidence.contains("mock click failure"),
            "{}",
            report.evidence
        );
        assert!(!report.suggested_action.is_empty());
        assert!(!report.action_outcome.is_empty());
    }

    #[test]
    fn other_run_failures_do_not_leak_and_policy_denial_is_readable() {
        let parsed = fixture();
        let summary = parsed.run_summary.as_ref().unwrap();
        let mut rows: VecDeque<NodeTrace> = parsed.traces.iter().cloned().collect();
        // An earlier row from a different run is failing; this run's own rows still win.
        rows[0].run_id = "other-run".into();
        rows[0].decision.outcome = "error".into();
        let report = failure_report(summary, &rows);
        assert_eq!(report.first_failed_node.as_deref(), Some("NextNode"));

        // A Policy/lease denial overrides action evidence with a readable explanation.
        let mut denied = summary.clone();
        denied.status = "failed".into();
        denied.failed_reason_code = Some("policy_approval_required".into());
        denied.error = Some(
            serde_json::from_value(json!({
                "maa_code": "InvalidParams",
                "category": "control",
                "message": "write_denied by policy",
                "retriable": false,
                "context": null
            }))
            .unwrap(),
        );
        let report = failure_report(&denied, &rows);
        assert_eq!(report.category, "permission_or_policy");
        assert!(report.summary.contains("Policy") || report.summary.contains("权限"));
        assert!(!report.suggested_action.is_empty());
    }

    #[test]
    fn failure_report_and_diagnosis_share_failure_node_and_detect_blocked_node() {
        let parsed = fixture();
        let summary = parsed.run_summary.as_ref().unwrap();
        let rows: VecDeque<NodeTrace> = parsed.traces.iter().cloned().collect();
        let diag = diagnosis::summarize(summary, &rows);
        let report = failure_report(summary, &rows);
        assert_eq!(diag.first_failed_node.as_deref(), Some("NextNode"));
        assert_eq!(report.first_failed_node, diag.first_failed_node);
        assert!(
            report.score.is_some_and(|s| s > 0.9),
            "expected NextNode observation score, got {:?}",
            report.score
        );

        let mut blocked_rows = rows.clone();
        blocked_rows[0].decision.outcome = "blocked_node".into();
        blocked_rows[0].decision.reason_code = "blocked_node".into();
        blocked_rows[0].decision.reason = "blocked_node: sanity_unreadable".into();
        let blocked_diag = diagnosis::summarize(summary, &blocked_rows);
        let blocked_report = failure_report(summary, &blocked_rows);
        assert_eq!(
            blocked_diag.first_failed_node.as_deref(),
            Some("StartAtHome")
        );
        assert_eq!(
            blocked_report.first_failed_node,
            blocked_diag.first_failed_node
        );
        assert_eq!(blocked_report.category, "popup_or_unknown_surface");

        let mut reason_only_rows = rows;
        reason_only_rows[0].decision.outcome = "unmatched".into();
        reason_only_rows[0].decision.reason_code = "blocked_node".into();
        let reason_diag = diagnosis::summarize(summary, &reason_only_rows);
        let reason_report = failure_report(summary, &reason_only_rows);
        assert_eq!(
            reason_diag.first_failed_node.as_deref(),
            Some("StartAtHome")
        );
        assert_eq!(
            reason_report.first_failed_node,
            reason_diag.first_failed_node
        );
    }
}
