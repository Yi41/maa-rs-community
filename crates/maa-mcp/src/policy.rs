//! Gateway policy: fixed at process start from command-line flags. Nothing at runtime can
//! raise it (there is no tool, resource or request that writes it).

use std::path::PathBuf;

use serde::Serialize;
use serde_json::{json, Value};

/// Task types that consume in-game resources or are irreversible. The daemon's task metadata
/// marks `FightStart`, `RecruitStart` and `MallBuyCredit` as consuming/irreversible, alongside
/// the legacy aggregate names; the gateway refuses all of them up front unless
/// `--allow-consuming` was given, so the refusal is explicit and audited. Policy defaults,
/// Ask decisions and lease/epoch/grant binding in the daemon still apply unchanged.
pub const CONSUMING_TASK_TYPES: &[&str] = &[
    "Fight",
    "Recruit",
    "Mall",
    "Infrast",
    "Roguelike",
    "Copilot",
    "SSSCopilot",
    "Reclamation",
    "FightStart",
    "RecruitStart",
    "MallBuyCredit",
    "GenericFight",
    "DailyRun",
];

/// Returns `true` if `task_type` consumes in-game resources, is irreversible, or is unknown
/// (fail-closed). Consults `maa_types::task::task_policy_metadata` as the authoritative catalog,
/// alongside legacy aggregate names in [`CONSUMING_TASK_TYPES`].
pub fn is_consuming_task_type(task_type: &str) -> bool {
    if CONSUMING_TASK_TYPES.contains(&task_type) {
        return true;
    }
    match maa_types::task::task_policy_metadata(task_type) {
        Some(meta) => meta.consuming || meta.irreversible,
        None => true,
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Policy {
    /// Controlled writes (task.* / core.screenshot / control.release) under an `ai` lease.
    pub allow_write: bool,
    /// Direct device input (`input.tap` / `input.swipe`). Needs `allow_write`, and the daemon
    /// must also run with `--direct-input` (two-key rule).
    pub direct_write: bool,
    /// `config.patch` under the `ai` lease. Needs `allow_write`; daemon needs `--ai-allow-config-patch`.
    pub allow_config_patch: bool,
    /// Allow appending task types listed in [`CONSUMING_TASK_TYPES`].
    pub allow_consuming: bool,
    /// While this file exists every write tool is refused (operator kill switch on disk).
    #[serde(skip)]
    pub kill_file: Option<PathBuf>,
    /// `maa_agent_diagnose` may read trace files below this directory; `None` turns that off.
    #[serde(skip)]
    pub trace_dir: Option<PathBuf>,
}

impl Policy {
    pub fn validate(&self) -> Result<(), String> {
        if (self.direct_write || self.allow_config_patch || self.allow_consuming)
            && !self.allow_write
        {
            return Err(
                "--direct-write / --allow-config-patch / --allow-consuming require --allow-write"
                    .into(),
            );
        }
        Ok(())
    }

    pub fn summary(&self) -> Value {
        json!({
            "mode": if self.direct_write { "direct_write" } else if self.allow_write { "controlled_write" } else { "read_only" },
            "allow_write": self.allow_write,
            "direct_write": self.direct_write,
            "allow_config_patch": self.allow_config_patch,
            "allow_consuming": self.allow_consuming,
            "trace_files_readable": self.trace_dir.is_some(),
            "kill_file": self.kill_file.as_ref().map(|p| p.display().to_string()),
            "change_policy": "restart maa-mcp with different flags (no runtime escalation)",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolClass {
    Read,
    Safety,
    Write,
    Direct,
    ConfigPatch,
}

impl ToolClass {
    pub fn enabled(self, p: &Policy) -> bool {
        match self {
            ToolClass::Read | ToolClass::Safety => true,
            ToolClass::Write => p.allow_write,
            ToolClass::Direct => p.allow_write && p.direct_write,
            ToolClass::ConfigPatch => p.allow_write && p.allow_config_patch,
        }
    }

    pub fn required_flag(self) -> &'static str {
        match self {
            ToolClass::Read | ToolClass::Safety => "",
            ToolClass::Write => "--allow-write",
            ToolClass::Direct => "--allow-write --direct-write (daemon: --direct-input)",
            ToolClass::ConfigPatch => {
                "--allow-write --allow-config-patch (daemon: --ai-allow-config-patch)"
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct ToolDef {
    pub name: &'static str,
    pub method: &'static str,
    pub class: ToolClass,
    pub description: &'static str,
    pub schema: Value,
}

fn empty() -> Value {
    json!({"type": "object", "properties": {}, "additionalProperties": false})
}
fn command_id_prop() -> Value {
    json!({"type": "string", "minLength": 1, "maxLength": 128,
           "description": "Reuse the same id only to retry the exact same call (daemon-side idempotency)"})
}
fn with_command_id(mut v: Value) -> Value {
    v["properties"]["command_id"] = command_id_prop();
    v
}

/// Full tool table (enabled or not). Built at runtime; filter with [`ToolClass::enabled`].
pub fn tools() -> Vec<ToolDef> {
    vec![
    ToolDef { name: "maa_status", method: "core.status", class: ToolClass::Read,
        description: "Core state, device connection, queue, current run, control owner/epoch, direct-write and kill-switch flags, and this gateway's policy.",
        schema: empty() },
    ToolDef { name: "maa_resource_info", method: "resource.info", class: ToolClass::Read,
        description: "Loaded resource summary (variant, node/template counts, OCR versions).", schema: empty() },
    ToolDef { name: "maa_policy_status", method: "policy.status", class: ToolClass::Read,
        description: "Read-only capability modes, bounded grants, remaining budgets and redacted policy audit. AI cannot grant or revoke.",
        schema: json!({"type":"object","properties":{"audit_limit":{"type":"integer","minimum":1,"maximum":256}},"additionalProperties":false}) },
    ToolDef { name: "maa_automation_status", method: "automation.status", class: ToolClass::Read,
        description: "Read-only default-off ADB recovery, notification and StartUp/Award schedule configuration.",
        schema: empty() },
    ToolDef { name: "maa_diagnosis_export", method: "diagnosis.export", class: ToolClass::Read,
        description: "Export a redacted screenshot-free diagnostic bundle into the daemon diagnostics directory and return its local path; no credentials or pixels.",
        schema: json!({"type":"object","properties":{"run_id":{"type":"string"}},"additionalProperties":false}) },
    ToolDef { name: "maa_task_catalog", method: "task.catalog", class: ToolClass::Read,
        description: "Supported task types (StartUp, Award) and their parameter schemas.", schema: empty() },
    ToolDef { name: "maa_trace_runs", method: "trace.runs", class: ToolClass::Read,
        description: "Retained runs, newest first. Pick a run_id here, then call maa_trace_query.",
        schema: json!({"type":"object","properties":{"limit":{"type":"integer","minimum":1,"maximum":200}},"additionalProperties":false}) },
    ToolDef { name: "maa_trace_query", method: "trace.query", class: ToolClass::Read,
        description: "NodeTrace rows plus run_summary and a diagnostic (last success, first failure, reason_code, candidates, last device action with dispatch/verification, recovery). tail=true returns the newest rows; query.has_more/next_since_seq page forward.",
        schema: json!({"type":"object","properties":{
            "run_id":{"type":"string"},"task_id":{"type":"integer"},"node":{"type":"string"},
            "since_seq":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":2000},
            "tail":{"type":"boolean"}},"additionalProperties":false}) },
    ToolDef { name: "maa_log_query", method: "log.query", class: ToolClass::Read,
        description: "Redacted daemon log ring buffer.",
        schema: json!({"type":"object","properties":{
            "since_seq":{"type":"integer","minimum":0},"level":{"type":"string","enum":["trace","debug","info","warn","error"]},
            "limit":{"type":"integer","minimum":1}},"additionalProperties":false}) },
    ToolDef { name: "maa_frame_get", method: "frame.get", class: ToolClass::Read,
        description: "Fetch a stored frame by frame_id, optionally cropped to roi [x,y,w,h] in actual frame pixels; delivery=base64 returns PNG bytes.",
        schema: json!({"type":"object","required":["frame_id"],"properties":{
            "frame_id":{"type":"string"},
            "roi":{"type":"array","items":{"type":"integer"},"minItems":4,"maxItems":4},
            "delivery":{"type":"string","enum":["file","base64"]}},"additionalProperties":false}) },
    ToolDef { name: "maa_observe_screenshot", method: "observe.screenshot", class: ToolClass::Read,
        description: "Read-only diagnostic capture of the current screen. No lease, never clicks, never changes state. Rate limited (2 s, shared); refused while a run owns the device.",
        schema: empty() },
    ToolDef { name: "maa_discover_surfaces", method: "core.discover_surfaces", class: ToolClass::Read,
        description: "Read-only discovery of connectable runtime surfaces (visible Windows desktop windows for provider=pc_window, or configured ADB target for provider=adb). No lease required.",
        schema: json!({"type":"object","properties":{
            "provider":{"type":"string","enum":["pc_window","adb"]}},"additionalProperties":false}) },
    ToolDef { name: "maa_probe_surface", method: "core.probe_surface", class: ToolClass::Read,
        description: "Read-only live health probe for the connected surface: on PC windows checks UIPI elevation mismatch, capture latency, black frames, letterbox bars, and actionable warnings. Optional bench_frames (1..=60) adds capture latency percentiles and FPS. No lease required.",
        schema: json!({"type":"object","properties":{
            "bench_frames":{"type":"integer","minimum":1,"maximum":60}},"additionalProperties":false}) },
    ToolDef { name: "maa_dump_blackbox", method: "core.dump_blackbox", class: ToolClass::Read,
        description: "Read-only diagnostic dump of the active surface's in-memory black-box keyframe ring buffer (up to 8 deduplicated thumbnails + manifest.json) into state_dir/blackbox/. No lease required.",
        schema: json!({"type":"object","properties":{
            "reason":{"type":"string"}},"additionalProperties":false}) },
    ToolDef { name: "maa_agent_state", method: "trace.runs+trace.query", class: ToolClass::Read,
        description: "Read-only account state projected from recorded runs. Every fact has a value, status (confirmed/observed/stale/unknown), confidence and source. Treat stale and unknown facts as not known.",
        schema: empty() },
    ToolDef { name: "maa_agent_plan", method: "trace.runs+trace.query", class: ToolClass::Read,
        description: "Read-only plan preview for a GoalSpec (schema maa-rs/agent-goal/1; `maa-agent schema` prints it): plan_hash, steps, budget, verdict and approval drafts for a human. Executes nothing and grants nothing.",
        schema: json!({"type":"object","required":["goal"],"properties":{
            "goal":{"type":"object","description":"GoalSpec: {schema, objectives:[{kind,...}], constraints?}. Outcomes and limits only; no coordinates."}},"additionalProperties":false}) },
    ToolDef { name: "maa_agent_diagnose", method: "trace.runs+trace.query", class: ToolClass::Read,
        description: "Read-only diagnosis of one recorded run: conclusion, first failure, failure class with evidence, unverified actions, missing evidence, and the first difference from the last successful run of the same task. `unknown` means the evidence is incomplete, not success. Pass run_id, or trace_file if the operator configured a trace directory.",
        schema: json!({"type":"object","properties":{
            "run_id":{"type":"string"},
            "trace_file":{"type":"string","description":"Relative path of a .json/.jsonl trace below the operator's trace directory"}},"additionalProperties":false}) },
    ToolDef { name: "maa_kill_switch", method: "control.kill_switch", class: ToolClass::Safety,
        description: "Emergency stop for AI control: disables direct input, stops the AI-owned run, revokes the AI lease, and blocks all further write tools in this gateway. Cannot be undone without restarting.",
        schema: empty() },
    ToolDef { name: "maa_task_append", method: "task.append", class: ToolClass::Write,
        description: "Append a task {type, params}. M2 slice: StartUp (params.start_game_enabled must be false) or Award (params {}).",
        schema: with_command_id(json!({"type":"object","required":["type"],"properties":{
            "type":{"type":"string"},"params":{"type":"object"}},"additionalProperties":false})) },
    ToolDef { name: "maa_task_start", method: "task.start", class: ToolClass::Write,
        description: "Start the first pending task; returns run_id.", schema: with_command_id(empty()) },
    ToolDef { name: "maa_task_pause", method: "task.pause", class: ToolClass::Write,
        description: "Pause at the next decision boundary.", schema: with_command_id(empty()) },
    ToolDef { name: "maa_task_resume", method: "task.resume", class: ToolClass::Write,
        description: "Resume a paused run.", schema: with_command_id(empty()) },
    ToolDef { name: "maa_task_stop", method: "task.stop", class: ToolClass::Write,
        description: "Stop the current run and clear pending tasks; already dispatched actions are unverified afterwards.",
        schema: with_command_id(empty()) },
    ToolDef { name: "maa_screenshot", method: "core.screenshot", class: ToolClass::Write,
        description: "Capture a frame as a write operation (failure moves the core to error). Prefer maa_observe_screenshot.",
        schema: with_command_id(empty()) },
    ToolDef { name: "maa_release_control", method: "control.release", class: ToolClass::Write,
        description: "Stop the run, drop pending tasks and release the AI lease.", schema: with_command_id(empty()) },
    ToolDef { name: "maa_tap", method: "input.tap", class: ToolClass::Direct,
        description: "DIRECT WRITE: tap actual frame pixel (x, y). Refused during runs. Result is dispatched, not verified: observe a fresh frame to confirm.",
        schema: with_command_id(json!({"type":"object","required":["x","y"],"properties":{
            "x":{"type":"integer","minimum":0},"y":{"type":"integer","minimum":0}},"additionalProperties":false})) },
    ToolDef { name: "maa_swipe", method: "input.swipe", class: ToolClass::Direct,
        description: "DIRECT WRITE: swipe (x1,y1)->(x2,y2) in actual frame pixels, duration_ms 50..5000 (default 300).",
        schema: with_command_id(json!({"type":"object","required":["x1","y1","x2","y2"],"properties":{
            "x1":{"type":"integer","minimum":0},"y1":{"type":"integer","minimum":0},"x2":{"type":"integer","minimum":0},"y2":{"type":"integer","minimum":0},
            "duration_ms":{"type":"integer","minimum":50,"maximum":5000}},"additionalProperties":false})) },
    ToolDef { name: "maa_config_patch", method: "config.patch", class: ToolClass::ConfigPatch,
        description: "Apply a validated config patch {patch}. Off unless both gateway and daemon allow it.",
        schema: with_command_id(json!({"type":"object","required":["patch"],"properties":{
            "patch":{"type":"object"}},"additionalProperties":false})) },
    ]
}
