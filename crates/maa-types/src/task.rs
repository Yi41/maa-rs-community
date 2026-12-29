use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Explicit task safety metadata shared by RPC catalog and the policy kernel.
/// Unknown/unregistered tasks fail closed as consuming; no heuristic name inference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskPolicyMetadata {
    pub task_type: &'static str,
    pub capability: &'static str,
    pub consuming: bool,
    pub irreversible: bool,
}

pub const TASK_POLICY_METADATA: &[TaskPolicyMetadata] = &[
    TaskPolicyMetadata {
        task_type: "StartUp",
        capability: "task:start",
        consuming: false,
        irreversible: false,
    },
    TaskPolicyMetadata {
        task_type: "Award",
        capability: "task:start",
        consuming: false,
        irreversible: false,
    },
    // Legacy API alias: task.append normalizes Mission to the Award implementation before execution.
    TaskPolicyMetadata {
        task_type: "Mission",
        capability: "task:start",
        consuming: false,
        irreversible: false,
    },
    TaskPolicyMetadata {
        task_type: "MailInspect",
        capability: "mail:inspect",
        consuming: false,
        irreversible: false,
    },
    TaskPolicyMetadata {
        task_type: "MailClaim",
        capability: "mail:claim",
        consuming: false,
        irreversible: false,
    },
    TaskPolicyMetadata {
        task_type: "FightInspect",
        capability: "fight:inspect",
        consuming: false,
        irreversible: false,
    },
    TaskPolicyMetadata {
        task_type: "FightStart",
        capability: "fight:start",
        consuming: true,
        irreversible: true,
    },
    TaskPolicyMetadata {
        task_type: "RecruitInspect",
        capability: "recruit:inspect",
        consuming: false,
        irreversible: false,
    },
    TaskPolicyMetadata {
        task_type: "RecruitStart",
        capability: "recruit:start",
        consuming: true,
        irreversible: true,
    },
    TaskPolicyMetadata {
        task_type: "MallInspect",
        capability: "mall:inspect",
        consuming: false,
        irreversible: false,
    },
    TaskPolicyMetadata {
        task_type: "MallBuyCredit",
        capability: "mall:buy_credit",
        consuming: true,
        irreversible: true,
    },
    TaskPolicyMetadata {
        task_type: "InfrastInspect",
        capability: "infrast:inspect",
        consuming: false,
        irreversible: false,
    },
    // Conservative base collect: only the confirmed one-click reward panel, no shift/drone.
    TaskPolicyMetadata {
        task_type: "InfrastCollect",
        capability: "infrast:collect",
        consuming: false,
        irreversible: false,
    },
    // Read-only, zero-click: is there anything to collect on an already-open mission page.
    TaskPolicyMetadata {
        task_type: "AwardInspect",
        capability: "award:inspect",
        consuming: false,
        irreversible: false,
    },
    // Read-only, zero-click: reads the sanity counter on an already-open 1-7 detail page or lobby.
    TaskPolicyMetadata {
        task_type: "SanityInspect",
        capability: "sanity:inspect",
        consuming: false,
        irreversible: false,
    },
    // Multi-resolution generic stage battle driver; spends sanity and cannot be undone.
    TaskPolicyMetadata {
        task_type: "GenericFight",
        capability: "fight:start",
        consuming: true,
        irreversible: true,
    },
    // Multi-resolution RIIC operator shift driver; reorganizes base assignments without spending sanity.
    TaskPolicyMetadata {
        task_type: "InfrastShift",
        capability: "infrast:collect",
        consuming: false,
        irreversible: false,
    },
    // Crash-recoverable daily orchestrator; fail-closed as consuming because plans may spend resources.
    TaskPolicyMetadata {
        task_type: "DailyRun",
        capability: "task:consuming",
        consuming: true,
        irreversible: true,
    },
    // Multi-slot public recruitment collector & ordinary-tag 09h00m dispatcher.
    TaskPolicyMetadata {
        task_type: "RecruitAuto",
        capability: "recruit:start",
        consuming: true,
        irreversible: true,
    },
    // Human-authorized credit-store daily claim + multi-item ordinary-material buyer (<=200/500).
    TaskPolicyMetadata {
        task_type: "MallAuto",
        capability: "mall:buy_credit",
        consuming: true,
        irreversible: true,
    },
    // Weekly annihilation proxy-card / optional full-battle runner.
    TaskPolicyMetadata {
        task_type: "Annihilation",
        capability: "fight:start",
        consuming: true,
        irreversible: true,
    },
];

pub fn task_policy_metadata(task_type: &str) -> Option<&'static TaskPolicyMetadata> {
    TASK_POLICY_METADATA
        .iter()
        .find(|m| m.task_type == task_type)
}

pub fn task_capability(task_type: &str) -> &'static str {
    task_policy_metadata(task_type).map_or("task:consuming", |m| m.capability)
}

/// Queue/control-plane capability for task lifecycle RPCs. Registering or starting a task only
/// takes `task:start`; the task's own runtime input capability (for example `mail:claim`) is
/// still enforced by the write executor at each dispatch. Unknown task types keep the
/// fail-closed `task:consuming` mapping.
pub fn task_control_capability(task_type: &str) -> &'static str {
    if task_policy_metadata(task_type).is_some() {
        "task:start"
    } else {
        task_capability(task_type)
    }
}

/// A JSON field that MAA allows to be either a single string or a list of strings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum StringOrList {
    One(String),
    Many(Vec<String>),
}

impl StringOrList {
    pub fn as_vec(&self) -> Vec<String> {
        match self {
            StringOrList::One(s) => vec![s.clone()],
            StringOrList::Many(v) => v.clone(),
        }
    }
}

/// A JSON field that MAA allows to be either a single number or a list of numbers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum NumberOrList {
    One(f64),
    Many(Vec<f64>),
}

/// One node of a MAA task chain (`resource/tasks/**/*.json`).
///
/// The struct follows `docs/zh-cn/protocol/task-schema.md` with camelCase field
/// names. Unknown fields (`Doc`, `*_Doc`, future additions) are kept in `extra`
/// so validation stays tolerant to upstream resource evolution.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskNode {
    pub algorithm: Option<String>,
    pub action: Option<String>,
    pub next: Vec<String>,
    pub sub: Vec<String>,
    pub sub_error_ignored: Option<bool>,
    pub base_task: Option<String>,
    pub max_times: Option<u32>,
    pub exceeded_next: Vec<String>,
    pub on_error_next: Vec<String>,
    pub pre_delay: Option<u64>,
    pub post_delay: Option<u64>,
    pub timeout: Option<u64>,
    pub roi: Option<[i32; 4]>,
    pub rect_move: Option<[i32; 4]>,
    pub reduce_other_times: Vec<String>,
    pub specific_rect: Option<[i32; 4]>,
    pub special_params: Vec<Value>,
    pub high_resolution_swipe_fix: Option<bool>,
    pub cache: Option<bool>,
    pub template: Option<StringOrList>,
    pub templ_threshold: Option<NumberOrList>,
    pub mask_range: Option<Vec<i32>>,
    pub color_scales: Option<Value>,
    pub color_with_close: Option<bool>,
    pub pure_color: Option<bool>,
    pub nms_distance: Option<i64>,
    pub method: Option<StringOrList>,
    pub text: Option<Vec<String>>,
    pub ocr_replace: Option<Vec<Vec<String>>>,
    pub full_match: Option<bool>,
    pub replace_full: Option<bool>,
    pub is_ascii: Option<bool>,
    pub order_by: Option<String>,
    pub without_det: Option<bool>,
    pub use_raw: Option<bool>,
    pub bin_threshold: Option<Vec<i32>>,
    pub input_text: Option<String>,
    pub count: Option<i64>,
    pub ratio: Option<f64>,
    pub detector: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl TaskNode {
    /// Resolved recognition algorithm, applying MAA defaults:
    /// missing `algorithm` means `MatchTemplate`.
    ///
    /// Inheritance handled (M0 subset): own node -> `baseTask` -> implicit/explicit
    /// `@` base (text after the last `@`).
    pub fn resolve_algorithm(&self, name: &str, nodes: &BTreeMap<String, TaskNode>) -> String {
        let mut seen: Vec<String> = Vec::new();
        let mut cur = name.to_string();
        let mut steps = 0usize;
        while !cur.is_empty() && !seen.contains(&cur) && steps < 32 {
            steps += 1;
            seen.push(cur.clone());
            if let Some(node) = nodes.get(&cur) {
                if let Some(a) = &node.algorithm {
                    return a.clone();
                }
                if let Some(bt) = node.base_task.as_deref() {
                    cur = bt.to_string();
                    continue;
                }
            }
            if let Some((_, base)) = cur.rsplit_once('@') {
                cur = base.to_string();
                continue;
            }
            break;
        }
        "MatchTemplate".to_string()
    }

    /// Resolved `template` list for a MatchTemplate node.
    ///
    /// Returns `(templates, from_explicit_template_field)`.
    pub fn resolve_templates(
        &self,
        name: &str,
        nodes: &BTreeMap<String, TaskNode>,
    ) -> (Vec<String>, bool) {
        let mut seen: Vec<String> = Vec::new();
        let mut cur = name.to_string();
        let mut steps = 0usize;
        while !cur.is_empty() && !seen.contains(&cur) && steps < 32 {
            steps += 1;
            seen.push(cur.clone());
            if let Some(node) = nodes.get(&cur) {
                if let Some(t) = &node.template {
                    return (t.as_vec(), true);
                }
                if let Some(bt) = node.base_task.as_deref() {
                    cur = bt.to_string();
                    continue;
                }
                // The first node without an explicit template decides the default.
                return (vec![format!("{cur}.png")], false);
            }
            if let Some((_, base)) = cur.rsplit_once('@') {
                cur = base.to_string();
                continue;
            }
            break;
        }
        (vec![format!("{name}.png")], false)
    }

    /// Resolved `action`, applying MAA default: missing means `DoNothing`.
    pub fn resolve_action(&self, name: &str, nodes: &BTreeMap<String, TaskNode>) -> String {
        let mut seen: Vec<String> = Vec::new();
        let mut cur = name.to_string();
        let mut steps = 0usize;
        while !cur.is_empty() && !seen.contains(&cur) && steps < 32 {
            steps += 1;
            seen.push(cur.clone());
            if let Some(node) = nodes.get(&cur) {
                if let Some(a) = &node.action {
                    return a.clone();
                }
                if let Some(bt) = node.base_task.as_deref() {
                    cur = bt.to_string();
                    continue;
                }
            }
            if let Some((_, base)) = cur.rsplit_once('@') {
                cur = base.to_string();
                continue;
            }
            break;
        }
        "DoNothing".to_string()
    }
}

/// Parameters for the `StartUp` task (M1 minimal closed loop).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StartUpParams {
    /// Client variant: `Official`, `Bilibili`, `YoStarEN`, `YoStarJP`, `YoStarKR`, `txwy`.
    pub client_type: String,
    pub start_game_enabled: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Default for StartUpParams {
    fn default() -> Self {
        Self {
            client_type: "Official".to_string(),
            start_game_enabled: true,
            extra: BTreeMap::new(),
        }
    }
}

/// One entry of the capability catalogue (`task.catalog`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskCatalogEntry {
    #[serde(rename = "type")]
    pub task_type: String,
    pub display_name: String,
    pub implemented: bool,
    pub params_schema: Value,
}
