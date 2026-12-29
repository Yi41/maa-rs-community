//! Generates JSON Schemas from the `maa-types` definitions and exposes
//! typed validation helpers used by `xtask` and the daemon.

use std::collections::BTreeMap;

use maa_types::{config, event, frame, status, task, trace};
use serde_json::Value;

/// Stable list of schema files generated into `schemas/`.
pub fn generate_all() -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    out.insert(
        "task-node.schema.json".to_string(),
        serde_json::to_value(schemars::schema_for!(task::TaskNode)).unwrap(),
    );
    out.insert(
        "task-params.schema.json".to_string(),
        serde_json::to_value(schemars::schema_for!(task::StartUpParams)).unwrap(),
    );
    out.insert(
        "task-catalog-entry.schema.json".to_string(),
        serde_json::to_value(schemars::schema_for!(task::TaskCatalogEntry)).unwrap(),
    );
    out.insert(
        "event.schema.json".to_string(),
        serde_json::to_value(schemars::schema_for!(event::EventEnvelope)).unwrap(),
    );
    out.insert(
        "log-record.schema.json".to_string(),
        serde_json::to_value(schemars::schema_for!(event::LogRecord)).unwrap(),
    );
    out.insert(
        "trace-record.schema.json".to_string(),
        serde_json::to_value(schemars::schema_for!(trace::NodeTrace)).unwrap(),
    );
    out.insert(
        "config.schema.json".to_string(),
        serde_json::to_value(schemars::schema_for!(config::CoreConfig)).unwrap(),
    );
    out.insert(
        "status.schema.json".to_string(),
        serde_json::to_value(schemars::schema_for!(status::StatusSnapshot)).unwrap(),
    );
    out.insert(
        "validation-report.schema.json".to_string(),
        serde_json::to_value(schemars::schema_for!(status::ValidationReport)).unwrap(),
    );
    out.insert(
        "frame-info.schema.json".to_string(),
        serde_json::to_value(schemars::schema_for!(frame::FrameInfo)).unwrap(),
    );
    out.insert(
        "run-summary.schema.json".to_string(),
        serde_json::to_value(schemars::schema_for!(trace::RunSummary)).unwrap(),
    );
    out.insert(
        "trace-query-result.schema.json".to_string(),
        serde_json::to_value(schemars::schema_for!(trace::TraceQueryResult)).unwrap(),
    );
    out.insert(
        "policy-status.schema.json".to_string(),
        serde_json::to_value(schemars::schema_for!(maa_types::policy::PolicyStatus)).unwrap(),
    );
    out.insert(
        "grant-request.schema.json".to_string(),
        serde_json::to_value(schemars::schema_for!(maa_types::policy::GrantRequest)).unwrap(),
    );
    out.insert(
        "automation-config.schema.json".to_string(),
        serde_json::to_value(schemars::schema_for!(
            maa_types::automation::AutomationConfig
        ))
        .unwrap(),
    );
    out.insert(
        "profile-config.schema.json".to_string(),
        serde_json::to_value(schemars::schema_for!(maa_types::profile::ProfilesRegistry)).unwrap(),
    );
    out
}

/// Schema-level validation for one task node (typed deserialization; unknown
/// fields are tolerated and collected into `TaskNode::extra`).
pub fn validate_task_node(value: &Value) -> Result<task::TaskNode, String> {
    if !value.is_object() {
        return Err("task node must be a JSON object".to_string());
    }
    serde_json::from_value(value.clone()).map_err(|e| e.to_string())
}
