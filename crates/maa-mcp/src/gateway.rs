//! Tool execution: argument hygiene, policy gate, single-device serial executor, `ai` lease
//! management (never takes over), local kill switch, redacted results and audit.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Map, Value};

use crate::audit::Audit;
use crate::policy::{tools, Policy, ToolClass, ToolDef, CONSUMING_TASK_TYPES};
use crate::{Backend, BackendError};

/// Daemon refusals after which the cached lease must not be reused.
const LEASE_INVALIDATING: &[&str] = &[
    "stale_or_missing_lease",
    "stale_epoch",
    "lease_held",
    "kill_switch_engaged",
    "write_denied",
];

pub struct Gateway {
    backend: Arc<dyn Backend>,
    policy: Policy,
    tools: Vec<ToolDef>,
    ai_key: Option<String>,
    lease: Mutex<Option<(String, u64)>>,
    /// Serial executor: at most one write in flight per gateway (the daemon also serializes
    /// device operations; this keeps ordering deterministic for a single model session).
    exec: Mutex<()>,
    killed: AtomicBool,
    audit: Audit,
}

impl Gateway {
    pub fn new(
        backend: Arc<dyn Backend>,
        policy: Policy,
        ai_key: Option<String>,
        audit: Audit,
    ) -> Result<Self, String> {
        policy.validate()?;
        if let Some(k) = &ai_key {
            if !(32..=128).contains(&k.len()) {
                return Err("AI write key must be 32..=128 characters".into());
            }
        }
        Ok(Self {
            backend,
            policy,
            tools: tools(),
            ai_key,
            lease: Mutex::new(None),
            exec: Mutex::new(()),
            killed: AtomicBool::new(false),
            audit,
        })
    }

    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    pub fn audit(&self) -> &Audit {
        &self.audit
    }

    pub fn is_killed(&self) -> bool {
        self.killed.load(Ordering::SeqCst)
            || self.policy.kill_file.as_ref().is_some_and(|p| p.exists())
    }

    /// Tools visible to the model: only the ones this process was started to allow.
    pub fn list_tools(&self) -> Vec<Value> {
        self.tools
            .iter()
            .filter(|t| t.class.enabled(&self.policy))
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "inputSchema": t.schema,
                    "annotations": {
                        "readOnlyHint": matches!(t.class, ToolClass::Read),
                        "destructiveHint": matches!(t.class, ToolClass::Direct | ToolClass::ConfigPatch),
                        "idempotentHint": matches!(t.class, ToolClass::Read | ToolClass::Safety),
                        "openWorldHint": false,
                    }
                })
            })
            .collect()
    }

    /// Run a tool. `Ok` = daemon result (redacted). `Err` = structured error for `isError`.
    pub fn call_tool(&self, name: &str, args: Value) -> Result<Value, BackendError> {
        let Some(tool) = self.tools.iter().find(|t| t.name == name) else {
            return Err(BackendError::policy(
                "unknown_tool",
                format!("unknown tool `{name}`"),
            ));
        };
        let started = std::time::Instant::now();
        let mut audit =
            json!({"tool": name, "class": tool.class, "method": tool.method, "args": args.clone()});
        let result = self.run(tool, args, &mut audit);
        audit["elapsed_ms"] = json!(started.elapsed().as_secs_f64() * 1000.0);
        match &result {
            Ok(_) => audit["ok"] = json!(true),
            Err(e) => {
                audit["ok"] = json!(false);
                audit["code"] = json!(e.code);
                audit["reason_code"] = json!(e.reason_code());
            }
        }
        self.audit.record(audit);
        result.map(|v| maa_types::redact::redact_value(&v))
    }

    fn run(&self, tool: &ToolDef, args: Value, audit: &mut Value) -> Result<Value, BackendError> {
        if !tool.class.enabled(&self.policy) {
            return Err(BackendError::policy(
                "tool_not_enabled",
                format!(
                    "`{}` is disabled in this gateway; a human must restart maa-mcp with {}",
                    tool.name,
                    tool.class.required_flag()
                ),
            ));
        }
        let mut args = check_args(tool, args)?;
        match tool.class {
            ToolClass::Read => self.read(tool, Value::Object(args)),
            ToolClass::Safety => self.kill_switch(),
            ToolClass::Write | ToolClass::Direct | ToolClass::ConfigPatch => {
                let command_id = match args.remove("command_id") {
                    Some(Value::String(s)) if !s.is_empty() && s.len() <= 128 => s,
                    Some(_) => {
                        return Err(BackendError::policy(
                            "invalid_command_id",
                            "command_id must be a 1..=128 char string",
                        ))
                    }
                    None => hex::encode(rand::random::<[u8; 16]>()),
                };
                if tool.method == "task.append" && !self.policy.allow_consuming {
                    let ty = args.get("type").and_then(Value::as_str).unwrap_or("");
                    if CONSUMING_TASK_TYPES.contains(&ty) {
                        return Err(BackendError::policy(
                            "consuming_action_disabled",
                            format!("task type `{ty}` consumes resources or is irreversible; not allowed without --allow-consuming"),
                        ));
                    }
                }
                audit["command_id"] = json!(command_id);
                self.write(tool.method, Value::Object(args), command_id, audit)
            }
        }
    }

    fn read(&self, tool: &ToolDef, params: Value) -> Result<Value, BackendError> {
        if tool.name == "maa_status" {
            let core = self.backend.call("core.status", json!({}))?;
            let control = self
                .backend
                .call("control.status", json!({}))
                .unwrap_or(Value::Null);
            let daemon_direct = control["direct_input"] == true;
            let direct_active = daemon_direct && self.policy.direct_write && !self.is_killed();
            return Ok(json!({
                "core": core,
                "control": control,
                "mcp": {
                    "policy": self.policy.summary(),
                    "killed": self.is_killed(),
                    "holds_lease": self.lease.lock().map(|l| l.is_some()).unwrap_or(false),
                    "direct_write_active": direct_active,
                    "banner": if direct_active { Some("DIRECT WRITE ENABLED: model can tap/swipe the device") } else { None },
                }
            }));
        }
        let trace_dir = self.policy.trace_dir.as_deref();
        if let Some(r) =
            crate::agent_tools::call(tool.name, self.backend.as_ref(), trace_dir, &params)
        {
            return r;
        }
        self.backend.call(tool.method, params)
    }

    fn kill_switch(&self) -> Result<Value, BackendError> {
        // Local stop first: even if the daemon is unreachable, this gateway writes nothing more.
        self.killed.store(true, Ordering::SeqCst);
        let _serial = self.exec.lock().unwrap_or_else(|p| p.into_inner());
        *self.lease.lock().unwrap_or_else(|p| p.into_inner()) = None;
        let daemon = self.backend.call("control.kill_switch", json!({}));
        Ok(json!({
            "gateway_writes_blocked": true,
            "daemon": match daemon {
                Ok(v) => v,
                Err(e) => json!({"error": e.to_json()}),
            }
        }))
    }

    fn check_kill(&self) -> Result<(), BackendError> {
        if self.is_killed() {
            return Err(BackendError::policy(
                "kill_switch_engaged",
                "kill switch engaged: write tools are blocked for the rest of this gateway session",
            ));
        }
        Ok(())
    }

    fn ensure_lease(&self) -> Result<(String, u64), BackendError> {
        let mut lease = self.lease.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(l) = lease.as_ref() {
            return Ok(l.clone());
        }
        let key = self.ai_key.as_ref().ok_or_else(|| {
            BackendError::policy(
                "ai_write_key_missing",
                "no AI write key configured (MAA_RS_AI_WRITE_KEY / --ai-key-file)",
            )
        })?;
        // Never sends expected_epoch: the AI can only take a free lease, never take over.
        let got = self
            .backend
            .call("control.acquire", json!({"owner": "ai", "write_key": key}))?;
        let id = got["lease_id"].as_str().unwrap_or_default().to_string();
        let epoch = got["epoch"]
            .as_u64()
            .ok_or_else(|| BackendError::transport("control.acquire returned no epoch"))?;
        *lease = Some((id.clone(), epoch));
        Ok((id, epoch))
    }

    fn write(
        &self,
        method: &str,
        mut params: Value,
        command_id: String,
        audit: &mut Value,
    ) -> Result<Value, BackendError> {
        self.check_kill()?;
        let _serial = self.exec.lock().unwrap_or_else(|p| p.into_inner());
        // Re-check after waiting: a kill switch pulled while we queued wins.
        self.check_kill()?;
        let (lease_id, epoch) = self.ensure_lease()?;
        audit["epoch"] = json!(epoch);
        params["_control"] =
            json!({"lease_id": lease_id, "epoch": epoch, "command_id": command_id});
        let res = self.backend.call(method, params);
        if let Err(e) = &res {
            if e.reason_code()
                .is_some_and(|r| LEASE_INVALIDATING.contains(&r))
            {
                *self.lease.lock().unwrap_or_else(|p| p.into_inner()) = None;
            }
        }
        res
    }
}

/// Object-only arguments, schema-declared keys only, never anything starting with `_`
/// (so `_control` or other daemon-internal fields cannot be smuggled through).
fn check_args(tool: &ToolDef, args: Value) -> Result<Map<String, Value>, BackendError> {
    let obj = match args {
        Value::Null => Map::new(),
        Value::Object(m) => m,
        _ => {
            return Err(BackendError::policy(
                "invalid_arguments",
                "arguments must be an object",
            ))
        }
    };
    let props = tool.schema.get("properties").and_then(Value::as_object);
    for key in obj.keys() {
        if key.starts_with('_') || !props.is_some_and(|p| p.contains_key(key)) {
            return Err(BackendError::policy(
                "invalid_arguments",
                format!("unexpected argument `{key}` for `{}`", tool.name),
            ));
        }
    }
    if let Some(req) = tool.schema.get("required").and_then(Value::as_array) {
        for r in req.iter().filter_map(Value::as_str) {
            if !obj.contains_key(r) {
                return Err(BackendError::policy(
                    "invalid_arguments",
                    format!("missing argument `{r}`"),
                ));
            }
        }
    }
    Ok(obj)
}
