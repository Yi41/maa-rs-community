//! Tool execution: argument hygiene, policy gate, single-device serial executor, `ai` lease
//! management (never takes over), local kill switch, redacted results and audit.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Map, Value};

use crate::audit::Audit;
use crate::policy::{is_consuming_task_type, tools, Policy, ToolClass, ToolDef};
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
                    if is_consuming_task_type(ty) {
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
        // Local stop first: even if the daemon is unreachable or a write holds `exec`,
        // this gateway writes nothing more. Notify `maad` immediately without blocking on `exec`.
        self.killed.store(true, Ordering::SeqCst);
        let daemon = self.backend.call("control.kill_switch", json!({}));
        *self.lease.lock().unwrap_or_else(|p| p.into_inner()) = None;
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
        if let Some(l) = self.lease.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
            return Ok(l.clone());
        }
        let key = self.ai_key.as_ref().ok_or_else(|| {
            BackendError::policy(
                "ai_write_key_missing",
                "no AI write key configured (MAA_RS_AI_WRITE_KEY / --ai-key-file)",
            )
        })?;
        // Release the lease mutex before the RPC so read-only `maa_status` and `kill_switch`
        // are never blocked on network I/O. Never sends expected_epoch: the AI can only take a
        // free lease, never take over.
        let got = self
            .backend
            .call("control.acquire", json!({"owner": "ai", "write_key": key}))?;
        let id = got["lease_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| BackendError::transport("control.acquire returned no lease_id"))?
            .to_string();
        let epoch = got["epoch"]
            .as_u64()
            .ok_or_else(|| BackendError::transport("control.acquire returned no epoch"))?;
        self.check_kill()?;
        *self.lease.lock().unwrap_or_else(|p| p.into_inner()) = Some((id.clone(), epoch));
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
    if let Some(props) = props {
        for (key, val) in &obj {
            if let Some(prop_schema) = props.get(key) {
                validate_value(key, val, prop_schema)?;
            }
        }
    }
    Ok(obj)
}

fn validate_value(key: &str, val: &Value, schema: &Value) -> Result<(), BackendError> {
    let invalid = |msg: String| BackendError::policy("invalid_arguments", msg);
    if let Some(ty) = schema.get("type").and_then(Value::as_str) {
        let ok = match ty {
            "string" => val.is_string(),
            "integer" => val.as_i64().is_some() || val.as_u64().is_some(),
            "number" => val.as_f64().is_some_and(f64::is_finite),
            "boolean" => val.is_boolean(),
            "object" => val.is_object(),
            "array" => val.is_array(),
            _ => true,
        };
        if !ok {
            return Err(invalid(format!("argument `{key}` must be of type `{ty}`")));
        }
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array) {
        if !allowed.contains(val) {
            return Err(invalid(format!(
                "argument `{key}` is not one of the allowed enum values"
            )));
        }
    }
    if let Some(s) = val.as_str() {
        let len = s.chars().count();
        if let Some(min) = schema.get("minLength").and_then(Value::as_u64) {
            if (len as u64) < min {
                return Err(invalid(format!(
                    "argument `{key}` length must be >= {min}"
                )));
            }
        }
        if let Some(max) = schema.get("maxLength").and_then(Value::as_u64) {
            if (len as u64) > max {
                return Err(invalid(format!(
                    "argument `{key}` length must be <= {max}"
                )));
            }
        }
    }
    if let Some(num) = val.as_f64() {
        if let Some(min) = schema.get("minimum").and_then(Value::as_f64) {
            if num < min {
                return Err(invalid(format!("argument `{key}` must be >= {min}")));
            }
        }
        if let Some(max) = schema.get("maximum").and_then(Value::as_f64) {
            if num > max {
                return Err(invalid(format!("argument `{key}` must be <= {max}")));
            }
        }
    }
    if let Some(arr) = val.as_array() {
        if let Some(min) = schema.get("minItems").and_then(Value::as_u64) {
            if (arr.len() as u64) < min {
                return Err(invalid(format!(
                    "argument `{key}` must have at least {min} item(s)"
                )));
            }
        }
        if let Some(max) = schema.get("maxItems").and_then(Value::as_u64) {
            if (arr.len() as u64) > max {
                return Err(invalid(format!(
                    "argument `{key}` must have at most {max} item(s)"
                )));
            }
        }
        if let Some(item_schema) = schema.get("items") {
            for (idx, item) in arr.iter().enumerate() {
                validate_value(&format!("{key}[{idx}]"), item, item_schema)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    struct BlockingMock {
        acquire_entered: Option<mpsc::Sender<()>>,
        acquire_release: Option<Mutex<mpsc::Receiver<()>>>,
        write_entered: Option<mpsc::Sender<()>>,
        write_release: Option<Mutex<mpsc::Receiver<()>>>,
        empty_lease_id: bool,
        kill_called: AtomicBool,
    }

    impl Backend for BlockingMock {
        fn call(&self, method: &str, _params: Value) -> Result<Value, BackendError> {
            match method {
                "core.status" => Ok(json!({"state": "idle"})),
                "control.status" => Ok(json!({"direct_input": true})),
                "control.kill_switch" => {
                    self.kill_called.store(true, Ordering::SeqCst);
                    Ok(json!({"killed": true}))
                }
                "control.acquire" => {
                    if let Some(tx) = &self.acquire_entered {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = &self.acquire_release {
                        let _ = rx.lock().unwrap().recv_timeout(Duration::from_secs(5));
                    }
                    Ok(json!({
                        "lease_id": if self.empty_lease_id { "" } else { "lease-1" },
                        "epoch": 1
                    }))
                }
                "input.tap" => {
                    if let Some(tx) = &self.write_entered {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = &self.write_release {
                        let _ = rx.lock().unwrap().recv_timeout(Duration::from_secs(5));
                    }
                    Ok(json!({"dispatched": true}))
                }
                _ => Ok(json!({})),
            }
        }
    }

    fn test_policy() -> Policy {
        Policy {
            allow_write: true,
            direct_write: true,
            ..Policy::default()
        }
    }

    #[test]
    fn kill_switch_notifies_daemon_without_waiting_on_exec_lock() {
        let (we_tx, we_rx) = mpsc::channel();
        let (wr_tx, wr_rx) = mpsc::channel();
        let backend = Arc::new(BlockingMock {
            acquire_entered: None,
            acquire_release: None,
            write_entered: Some(we_tx),
            write_release: Some(Mutex::new(wr_rx)),
            empty_lease_id: false,
            kill_called: AtomicBool::new(false),
        });
        let gw = Arc::new(
            Gateway::new(
                backend.clone(),
                test_policy(),
                Some("k".repeat(32)),
                Audit::new(None),
            )
            .unwrap(),
        );
        let gw_w = gw.clone();
        let writer = std::thread::spawn(move || gw_w.call_tool("maa_tap", json!({"x": 1, "y": 2})));
        we_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        // kill_switch must reach backend immediately even while writer holds `exec`.
        let res = gw.call_tool("maa_kill_switch", json!({})).unwrap();
        assert_eq!(res["gateway_writes_blocked"], true);
        assert!(backend.kill_called.load(Ordering::SeqCst));

        wr_tx.send(()).unwrap();
        let _ = writer.join().unwrap();
    }

    #[test]
    fn ensure_lease_rejects_empty_lease_id_and_does_not_block_status() {
        let backend_empty = Arc::new(BlockingMock {
            acquire_entered: None,
            acquire_release: None,
            write_entered: None,
            write_release: None,
            empty_lease_id: true,
            kill_called: AtomicBool::new(false),
        });
        let gw_empty = Gateway::new(
            backend_empty,
            test_policy(),
            Some("k".repeat(32)),
            Audit::new(None),
        )
        .unwrap();
        let err = gw_empty
            .call_tool("maa_tap", json!({"x": 1, "y": 2}))
            .unwrap_err();
        assert!(err.message.contains("lease_id"));

        let (ae_tx, ae_rx) = mpsc::channel();
        let (ar_tx, ar_rx) = mpsc::channel();
        let backend_block = Arc::new(BlockingMock {
            acquire_entered: Some(ae_tx),
            acquire_release: Some(Mutex::new(ar_rx)),
            write_entered: None,
            write_release: None,
            empty_lease_id: false,
            kill_called: AtomicBool::new(false),
        });
        let gw = Arc::new(
            Gateway::new(
                backend_block,
                test_policy(),
                Some("k".repeat(32)),
                Audit::new(None),
            )
            .unwrap(),
        );
        let gw_w = gw.clone();
        let writer = std::thread::spawn(move || gw_w.call_tool("maa_tap", json!({"x": 1, "y": 2})));
        ae_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        // Read-only maa_status must succeed without blocking on control.acquire RPC.
        let status = gw.call_tool("maa_status", json!({})).unwrap();
        assert_eq!(status["mcp"]["holds_lease"], false);

        ar_tx.send(()).unwrap();
        let _ = writer.join().unwrap().unwrap();
    }

    #[test]
    fn check_args_validates_types_bounds_enums_and_swipe_schema() {
        let catalog = tools();
        let swipe = catalog.iter().find(|t| t.name == "maa_swipe").unwrap();
        assert!(check_args(
            swipe,
            json!({"x1": -1, "y1": 0, "x2": 10, "y2": 10, "duration_ms": 300})
        )
        .is_err());
        assert!(check_args(
            swipe,
            json!({"x1": 0, "y1": 0, "x2": 10, "y2": 10, "duration_ms": 10})
        )
        .is_err());
        assert!(check_args(
            swipe,
            json!({"x1": 0, "y1": 0, "x2": 10, "y2": 10, "duration_ms": 6000})
        )
        .is_err());
        assert!(check_args(
            swipe,
            json!({"x1": 0, "y1": 0, "x2": 10, "y2": 10, "duration_ms": 300})
        )
        .is_ok());

        let log_q = catalog.iter().find(|t| t.name == "maa_log_query").unwrap();
        assert!(check_args(log_q, json!({"level": "verbose"})).is_err());
        assert!(check_args(log_q, json!({"limit": "10"})).is_err());
        assert!(check_args(log_q, json!({"level": "info", "limit": 10})).is_ok());

        let frame = catalog.iter().find(|t| t.name == "maa_frame_get").unwrap();
        assert!(check_args(frame, json!({"frame_id": "f1", "roi": [1, 2, 3]})).is_err());
        assert!(check_args(frame, json!({"frame_id": "f1", "roi": [1, 2, 3, "4"]})).is_err());
        assert!(check_args(frame, json!({"frame_id": "f1", "roi": [0, 0, 100, 100]})).is_ok());
    }
}
