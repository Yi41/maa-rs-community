//! JSON-RPC parameter parsing, lease admission, and method execution.

use std::sync::Arc;

use maa_core::{level_rank, AdmittedWrite, CoreService};
use maa_types::automation::AutomationConfig;
use maa_types::policy::{GrantRequest, PolicyRequest};
use serde_json::{json, Value};

use crate::discovery::PROTOCOL_VERSION;
use crate::jsonrpc::{
    canonical_error_code, maa_error_to_rpc, notification, RpcError, RpcRequest, RpcResponse,
    INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, PARSE_ERROR,
};

use super::catalog::catalog;
use super::discover::discover_doc;
use super::{ConnSession, WRITES};

fn parse_params_obj(params: &Value) -> Result<serde_json::Map<String, Value>, RpcError> {
    match params {
        Value::Null => Ok(serde_json::Map::new()),
        Value::Object(m) => Ok(m.clone()),
        _ => Err(RpcError::new(INVALID_PARAMS, "params must be an object")),
    }
}

fn opt_u64(m: &serde_json::Map<String, Value>, key: &str) -> Result<Option<u64>, RpcError> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| {
            RpcError::new(
                INVALID_PARAMS,
                format!("`{key}` must be an unsigned integer"),
            )
        }),
    }
}

fn opt_bool(m: &serde_json::Map<String, Value>, key: &str) -> Result<Option<bool>, RpcError> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_bool()
            .map(Some)
            .ok_or_else(|| RpcError::new(INVALID_PARAMS, format!("`{key}` must be a boolean"))),
    }
}

fn opt_i32(m: &serde_json::Map<String, Value>, key: &str) -> Result<Option<i32>, RpcError> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| {
                RpcError::new(INVALID_PARAMS, format!("`{key}` must be a 32-bit integer"))
            }),
    }
}

fn req_i64(m: &serde_json::Map<String, Value>, key: &str) -> Result<i64, RpcError> {
    match m.get(key) {
        Some(v) => v
            .as_i64()
            .ok_or_else(|| RpcError::new(INVALID_PARAMS, format!("`{key}` must be an integer"))),
        None => Err(RpcError::new(INVALID_PARAMS, format!("missing `{key}`"))),
    }
}

fn req_i32(m: &serde_json::Map<String, Value>, key: &str) -> Result<i32, RpcError> {
    opt_i32(m, key)?.ok_or_else(|| RpcError::new(INVALID_PARAMS, format!("missing `{key}`")))
}

fn parse_roi(m: &serde_json::Map<String, Value>, key: &str) -> Result<Option<[i32; 4]>, RpcError> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) if a.len() == 4 => {
            let mut out = [0i32; 4];
            for (i, v) in a.iter().enumerate() {
                out[i] = v
                    .as_i64()
                    .and_then(|n| i32::try_from(n).ok())
                    .ok_or_else(|| {
                        RpcError::new(INVALID_PARAMS, format!("`{key}[{i}]` must be an integer"))
                    })?;
            }
            Ok(Some(out))
        }
        Some(_) => Err(RpcError::new(
            INVALID_PARAMS,
            format!("`{key}` must be [x, y, w, h] (actual frame pixels)"),
        )),
    }
}

fn opt_str<'a>(
    m: &'a serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, RpcError> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .map(Some)
            .ok_or_else(|| RpcError::new(INVALID_PARAMS, format!("`{key}` must be a string"))),
    }
}

fn denied(code: &str) -> RpcError {
    RpcError::new(-32001, code).with_data(json!({
        "category":"control",
        "reason_code":code,
        "error_code":canonical_error_code(code),
        "retriable":code=="busy"
    }))
}

pub fn dispatch(
    core: &Arc<CoreService>,
    session: &mut ConnSession,
    method: &str,
    mut params: Value,
) -> (Result<Value, RpcError>, Vec<String>) {
    let mut replay = Vec::new();
    let result = match method {
        "control.status" => core.control_status().map_err(denied),
        "control.kill_switch" => core.kill_switch().map_err(denied),
        "control.coop_revoke" => core.coop_revoke().map_err(|e| maa_error_to_rpc(&e)),
        "control.coop_status" => Ok(core.coop_status()),
        "control.acquire" => core
            .acquire(&params, hex::encode(rand::random::<[u8; 32]>()))
            .map_err(denied),
        m if WRITES.contains(&m) => {
            let proof = params
                .as_object_mut()
                .and_then(|p| p.remove("_control"))
                .unwrap_or(Value::Null);
            core.admit_with_write(method, &params, &proof, |ctx| {
                let (result, rp) = execute(core, session, method, params.clone(), Some(ctx));
                replay = rp;
                json!(result)
            })
            .map_err(denied)
            .and_then(|v| {
                serde_json::from_value::<Result<Value, RpcError>>(v)
                    .unwrap_or_else(|_| Err(denied("cache_error")))
            })
        }
        _ => return execute(core, session, method, params, None),
    };
    (result, replay)
}

fn execute(
    core: &Arc<CoreService>,
    session: &mut ConnSession,
    method: &str,
    params: Value,
    ctx: Option<&AdmittedWrite>,
) -> (Result<Value, RpcError>, Vec<String>) {
    let mut replay = Vec::new();
    let res: Result<Value, RpcError> = (|| match method {
        "system.ping" => Ok(json!({
            "version": core.version(),
            "uptime_ms": core.uptime_ms(),
            "protocol_version": PROTOCOL_VERSION,
            "started_at": core.started_at(),
            "state_dir": core.state_dir().display().to_string(),
        })),
        "rpc.discover" => Ok(discover_doc(core)),
        "control.release" => {
            if core.status().current_run.is_some() {
                core.task_stop().map_err(|e| maa_error_to_rpc(&e))?;
            }
            Ok(json!({"released":true}))
        }
        "daemon.shutdown" => {
            if core.status().current_run.is_some() {
                core.task_stop().map_err(|e| maa_error_to_rpc(&e))?;
            }
            session.shutdown_requested = true;
            Ok(json!({"ok": true}))
        }
        "core.status" => {
            let mut status = serde_json::to_value(core.status()).unwrap_or(Value::Null);
            status["policy"] =
                serde_json::to_value(core.policy().status(20)).unwrap_or(Value::Null);
            status["automation"] = core.automation().status();
            status["write_executor"] = core.write_executor_snapshot();
            status["coop_grant"] = core.coop_grant_status();
            status["in_flight_unknown"] = json!(core.write_in_flight_unknown());
            Ok(status)
        }
        "resource.info" => Ok(core.resource_info()),
        "resource.validate" => {
            let m = parse_params_obj(&params)?;
            let root = opt_str(&m, "root")?;
            let report = core.validate_resource(root.map(std::path::Path::new));
            Ok(serde_json::to_value(report).unwrap_or(Value::Null))
        }
        "resource.resolve_task" => {
            let m = parse_params_obj(&params)?;
            let name = opt_str(&m, "name")?
                .ok_or_else(|| RpcError::new(INVALID_PARAMS, "missing `name`"))?;
            core.resolve_task(name).map_err(|e| maa_error_to_rpc(&e))
        }
        "task.catalog" => Ok(catalog()),
        "log.query" => {
            let m = parse_params_obj(&params)?;
            let since = opt_u64(&m, "since_seq")?;
            let level = opt_str(&m, "level")?;
            let limit = opt_u64(&m, "limit")?.map(|v| v as usize);
            Ok(serde_json::to_value(core.log_query(since, level, limit)).unwrap_or(Value::Null))
        }
        "trace.last" => {
            let m = parse_params_obj(&params)?;
            let limit = opt_u64(&m, "limit")?.map(|v| v as usize);
            Ok(serde_json::to_value(core.trace_last(limit)).unwrap_or(Value::Null))
        }
        "config.get" => Ok(serde_json::to_value(core.config()).unwrap_or(Value::Null)),
        "config.patch" => {
            let m = parse_params_obj(&params)?;
            let patch = m
                .get("patch")
                .cloned()
                .ok_or_else(|| RpcError::new(INVALID_PARAMS, "missing `patch`"))?;
            let cfg = core
                .config_patch(&patch)
                .map_err(|e| maa_error_to_rpc(&e))?;
            Ok(serde_json::to_value(cfg).unwrap_or(Value::Null))
        }
        "core.connect" => {
            let m = parse_params_obj(&params)?;
            core.connect(&Value::Object(m))
                .map_err(|e| maa_error_to_rpc(&e))
        }
        "core.disconnect" => core.disconnect().map_err(|e| maa_error_to_rpc(&e)),
        "core.screenshot" => {
            let info = core.screenshot().map_err(|e| maa_error_to_rpc(&e))?;
            Ok(serde_json::to_value(info).unwrap_or(Value::Null))
        }
        "core.discover_surfaces" => {
            let m = parse_params_obj(&params)?;
            let provider = opt_str(&m, "provider")?;
            core.discover_surfaces(provider)
                .map_err(|e| maa_error_to_rpc(&e))
        }
        "core.probe_surface" => {
            let m = parse_params_obj(&params)?;
            let bench_frames =
                match opt_u64(&m, "bench_frames")? {
                    Some(v) => Some(u32::try_from(v).map_err(|_| {
                        RpcError::new(INVALID_PARAMS, "bench_frames out of u32 range")
                    })?),
                    None => None,
                };
            core.probe_surface_with_bench(bench_frames)
                .map_err(|e| maa_error_to_rpc(&e))
        }
        "core.dump_blackbox" => {
            let m = parse_params_obj(&params)?;
            let reason = opt_str(&m, "reason")?;
            core.dump_blackbox(reason).map_err(|e| maa_error_to_rpc(&e))
        }
        "task.append" => {
            let m = parse_params_obj(&params)?;
            let task_type = opt_str(&m, "type")?
                .ok_or_else(|| RpcError::new(INVALID_PARAMS, "missing `type`"))?;
            let task_params = m.get("params").cloned().unwrap_or_else(|| json!({}));
            let entry = core
                .task_append(task_type, task_params)
                .map_err(|e| maa_error_to_rpc(&e))?;
            Ok(serde_json::to_value(entry).unwrap_or(Value::Null))
        }
        "task.update" => {
            let m = parse_params_obj(&params)?;
            let task_id = req_i32(&m, "task_id")?;
            let task_params = m
                .get("params")
                .cloned()
                .ok_or_else(|| RpcError::new(INVALID_PARAMS, "missing `params`"))?;
            let entry = core
                .task_update(task_id, task_params)
                .map_err(|e| maa_error_to_rpc(&e))?;
            Ok(serde_json::to_value(entry).unwrap_or(Value::Null))
        }
        "task.remove" => {
            let m = parse_params_obj(&params)?;
            let task_id = req_i32(&m, "task_id")?;
            let entry = core
                .task_remove(task_id)
                .map_err(|e| maa_error_to_rpc(&e))?;
            Ok(serde_json::to_value(entry).unwrap_or(Value::Null))
        }
        "task.list" => Ok(serde_json::to_value(core.task_list()).unwrap_or(Value::Null)),
        "task.start" => {
            let lease_ctx = match ctx {
                Some(c) => c.clone(),
                None => core.local_write_context("task.start", "task-start", "task:start", false),
            };
            let actor = if lease_ctx.lease_holder.is_empty() {
                "client".to_string()
            } else {
                lease_ctx.lease_holder.clone()
            };
            core.task_start_with_actor_and_lease(&actor, lease_ctx)
                .map_err(|e| maa_error_to_rpc(&e))
        }
        "task.pause" => core.task_pause().map_err(|e| maa_error_to_rpc(&e)),
        "task.resume" => core.task_resume().map_err(|e| maa_error_to_rpc(&e)),
        "task.stop" => core.task_stop().map_err(|e| maa_error_to_rpc(&e)),
        "trace.query" => {
            let m = parse_params_obj(&params)?;
            let run_id = opt_str(&m, "run_id")?;
            let task_id = opt_i32(&m, "task_id")?;
            let node = opt_str(&m, "node")?;
            let profile_id = opt_str(&m, "profile_id")?;
            let since = opt_u64(&m, "since_seq")?;
            let limit = opt_u64(&m, "limit")?.map(|v| v as usize);
            let tail = opt_bool(&m, "tail")?.unwrap_or(false);
            let result = core
                .trace_query_page_filtered(run_id, task_id, node, since, limit, tail, profile_id)
                .map_err(|e| maa_error_to_rpc(&e))?;
            Ok(serde_json::to_value(result).unwrap_or(Value::Null))
        }
        "trace.runs" => {
            let m = parse_params_obj(&params)?;
            let limit = opt_u64(&m, "limit")?.map(|v| v as usize);
            let profile_id = opt_str(&m, "profile_id")?;
            Ok(
                serde_json::to_value(core.trace_runs_filtered(limit, profile_id))
                    .unwrap_or(Value::Null),
            )
        }
        "input.tap" => {
            let m = parse_params_obj(&params)?;
            let x = req_i64(&m, "x")?;
            let y = req_i64(&m, "y")?;
            let lease_ctx = match ctx {
                Some(c) => c.clone(),
                None => core.local_write_context(
                    "input.tap",
                    &format!("local-tap-{}", core.write_in_flight_unknown()),
                    "input:tap",
                    true,
                ),
            };
            core.input_tap_admitted(x, y, &lease_ctx)
                .map_err(|e| maa_error_to_rpc(&e))
        }
        "input.swipe" => {
            let m = parse_params_obj(&params)?;
            let from = (req_i64(&m, "x1")?, req_i64(&m, "y1")?);
            let to = (req_i64(&m, "x2")?, req_i64(&m, "y2")?);
            let duration = opt_u64(&m, "duration_ms")?.unwrap_or(300);
            let lease_ctx = match ctx {
                Some(c) => c.clone(),
                None => core.local_write_context(
                    "input.swipe",
                    &format!("local-swipe-{}", core.write_in_flight_unknown()),
                    "input:swipe",
                    true,
                ),
            };
            core.input_swipe_admitted(from, to, duration, &lease_ctx)
                .map_err(|e| maa_error_to_rpc(&e))
        }
        "observe.screenshot" => {
            core.policy()
                .enforce(&PolicyRequest {
                    capability: "capture".into(),
                    actor: "read_client".into(),
                    source: "observe_screenshot".into(),
                    ..PolicyRequest::default()
                })
                .map_err(|e| maa_error_to_rpc(&e))?;
            let info = core
                .observe_screenshot()
                .map_err(|e| maa_error_to_rpc(&e))?;
            Ok(serde_json::to_value(info).unwrap_or(Value::Null))
        }
        "control.coop_grant" => {
            let lease_ctx = ctx.ok_or_else(|| denied("write_denied"))?;
            core.coop_grant_create(&params, lease_ctx)
                .map_err(|e| maa_error_to_rpc(&e))
        }
        "automation.status" => Ok(core.automation().status()),
        "automation.configure" => {
            let config: AutomationConfig = serde_json::from_value(params["config"].clone())
                .map_err(|e| {
                    RpcError::new(INVALID_PARAMS, format!("invalid automation config: {e}"))
                })?;
            let owner = ctx
                .map(|c| c.lease_holder.clone())
                .filter(|o| !o.is_empty())
                .or_else(|| {
                    core.control_status()
                        .ok()
                        .and_then(|c| c["owner"].as_str().map(str::to_string))
                })
                .unwrap_or_else(|| "human".into());
            core.automation()
                .configure(core, config, &owner)
                .map_err(|e| maa_error_to_rpc(&e))
        }
        "automation.test_webhook" => {
            let m = parse_params_obj(&params)?;
            let url = opt_str(&m, "webhook_url")?;
            core.automation_test_webhook(url)
                .map_err(|e| maa_error_to_rpc(&e))
        }
        "infrast.preview_shift" => core
            .infrast_preview_shift(&params)
            .map_err(|e| maa_error_to_rpc(&e)),
        "profile.list" => Ok(core.profile_list()),
        "profile.upsert" => core
            .profile_upsert(&params)
            .map_err(|e| maa_error_to_rpc(&e)),
        "profile.delete" => core
            .profile_delete(&params)
            .map_err(|e| maa_error_to_rpc(&e)),
        "profile.switch" => core
            .profile_switch(&params)
            .map_err(|e| maa_error_to_rpc(&e)),
        "profile.rotation.preview" => core
            .profile_rotation_preview(&params)
            .map_err(|e| maa_error_to_rpc(&e)),
        "profile.rotation.start" => {
            let lease_ctx = match ctx {
                Some(c) => c.clone(),
                None => core.local_write_context(
                    "profile.rotation.start",
                    "profile-rotation-start",
                    "task:start",
                    false,
                ),
            };
            core.profile_rotation_start(&params, &lease_ctx)
                .map_err(|e| maa_error_to_rpc(&e))
        }
        "profile.rotation.stop" => core
            .profile_rotation_stop()
            .map_err(|e| maa_error_to_rpc(&e)),
        "profile.rotation.status" => Ok(core.profile_rotation_status()),
        "diagnosis.export" => {
            core.policy()
                .enforce(&PolicyRequest {
                    capability: "export_bundle".into(),
                    actor: "read_client".into(),
                    source: "diagnosis_export".into(),
                    ..PolicyRequest::default()
                })
                .map_err(|e| maa_error_to_rpc(&e))?;
            core.export_diagnostic_bundle(params["run_id"].as_str(), params["out"].as_str())
                .map_err(|e| RpcError::new(-32000, e))
        }
        "policy.status" => {
            let m = parse_params_obj(&params)?;
            let limit = opt_u64(&m, "audit_limit")?.unwrap_or(50) as usize;
            Ok(serde_json::to_value(core.policy().status(limit)).unwrap_or(Value::Null))
        }
        "policy.grant" => {
            let request: GrantRequest = serde_json::from_value(params)
                .map_err(|e| RpcError::new(INVALID_PARAMS, format!("invalid grant: {e}")))?;
            let active = core.status().current_run.map(|r| r.run_id);
            // Experimental ADR-008: ctx.actor_kind == human_cli with lease_holder == "ai" means
            // a human CLI signed under the active AI lease. Keep the human-facing authorizer
            // ("cli") while binding the consuming grant to the AI lease holder ("ai") + epoch.
            let ai_lease_grant =
                ctx.is_some_and(|c| c.actor_kind == "human_cli" && c.lease_holder == "ai");
            let owner = if ai_lease_grant {
                "cli".to_string()
            } else {
                ctx.map(|c| c.lease_holder.clone())
                    .filter(|o| !o.is_empty())
                    .or_else(|| {
                        core.control_status()
                            .ok()
                            .and_then(|c| c["owner"].as_str().map(str::to_string))
                    })
                    .unwrap_or_else(|| "human".into())
            };
            let binding_holder = if ai_lease_grant {
                "ai".to_string()
            } else {
                owner.clone()
            };
            if binding_holder == "ai"
                && maa_core::policy::is_consuming_capability(&request.capability)
                && request.subject != "ai"
            {
                return Err(RpcError::new(
                    INVALID_PARAMS,
                    "an ai-lease-bound consuming grant requires subject=ai",
                ));
            }
            let epoch = ctx
                .map(|c| c.epoch)
                .or_else(|| core.control_status().ok().and_then(|c| c["epoch"].as_u64()));
            let grant = core
                .policy()
                .grant_bound(
                    request,
                    &owner,
                    active.as_deref(),
                    epoch.map(|epoch| maa_core::GrantLeaseBinding {
                        lease_holder: binding_holder,
                        epoch,
                    }),
                )
                .map_err(|e| maa_error_to_rpc(&e))?;
            Ok(serde_json::to_value(grant).unwrap_or(Value::Null))
        }
        "policy.revoke" => {
            let m = parse_params_obj(&params)?;
            let id = opt_str(&m, "grant_id")?
                .ok_or_else(|| RpcError::new(INVALID_PARAMS, "missing grant_id"))?;
            let owner =
                if ctx.is_some_and(|c| c.actor_kind == "human_cli" && c.lease_holder == "ai") {
                    "cli".to_string()
                } else {
                    ctx.map(|c| c.lease_holder.clone())
                        .filter(|o| !o.is_empty())
                        .or_else(|| {
                            core.control_status()
                                .ok()
                                .and_then(|c| c["owner"].as_str().map(str::to_string))
                        })
                        .unwrap_or_else(|| "human".into())
                };
            core.policy()
                .revoke(id, &owner)
                .map_err(|e| maa_error_to_rpc(&e))
        }
        "frame.get" => {
            let m = parse_params_obj(&params)?;
            let frame_id = opt_str(&m, "frame_id")?
                .ok_or_else(|| RpcError::new(INVALID_PARAMS, "missing `frame_id`"))?;
            let roi = parse_roi(&m, "roi")?;
            let delivery = opt_str(&m, "delivery")?.unwrap_or("file");
            let info = core
                .frame_get(frame_id, roi, delivery)
                .map_err(|e| maa_error_to_rpc(&e))?;
            Ok(serde_json::to_value(info).unwrap_or(Value::Null))
        }
        "events.subscribe" => {
            let m = parse_params_obj(&params)?;
            let since = opt_u64(&m, "since_seq")?;
            let kinds: Option<Vec<String>> = match m.get("kinds") {
                None | Some(Value::Null) => None,
                Some(Value::Array(a)) => {
                    let mut out = Vec::with_capacity(a.len());
                    for (i, v) in a.iter().enumerate() {
                        let s = v.as_str().ok_or_else(|| {
                            RpcError::new(INVALID_PARAMS, format!("`kinds[{i}]` must be a string"))
                        })?;
                        out.push(s.to_string());
                    }
                    Some(out)
                }
                Some(_) => {
                    return Err(RpcError::new(
                        INVALID_PARAMS,
                        "`kinds` must be an array of strings",
                    ))
                }
            };
            let (logs, min_rank) = match m.get("logs") {
                None | Some(Value::Null) | Some(Value::Bool(false)) => (false, 0u8),
                Some(Value::Bool(true)) => (true, 0u8),
                Some(Value::Object(obj)) => {
                    let min = match opt_str(obj, "level")? {
                        None => 0u8,
                        Some(lvl) => {
                            if !matches!(
                                lvl,
                                "trace" | "debug" | "info" | "warn" | "warning" | "error"
                            ) {
                                return Err(RpcError::new(
                                    INVALID_PARAMS,
                                    format!("invalid logs.level `{lvl}`"),
                                ));
                            }
                            level_rank(lvl)
                        }
                    };
                    (true, min)
                }
                Some(_) => {
                    return Err(RpcError::new(
                        INVALID_PARAMS,
                        "`logs` must be a boolean or an object {level?}",
                    ))
                }
            };
            session.events_subscribed = true;
            session.logs_subscribed = logs;
            session.log_min_rank = min_rank;
            session.kinds = kinds.clone();
            let events = core.events_since(since, kinds.as_deref());
            for ev in &events {
                replay.push(notification(
                    "event",
                    serde_json::to_value(ev).unwrap_or(Value::Null),
                ));
            }
            Ok(json!({
                "subscribed": true,
                "replay_from": since,
                "replay_count": events.len(),
                "logs": logs,
                "log_min_level_rank": min_rank,
            }))
        }
        "events.unsubscribe" => {
            session.events_subscribed = false;
            session.logs_subscribed = false;
            session.log_min_rank = 0;
            session.kinds = None;
            Ok(json!({"subscribed": false}))
        }
        other => Err(
            RpcError::new(METHOD_NOT_FOUND, format!("method not found: {other}")).with_data(
                json!({
                    "maa_code": "NotFound",
                    "category": "lookup",
                    "retriable": false,
                    "context": {"hint": "call rpc.discover for the implemented method list"},
                }),
            ),
        ),
    })();
    (res, replay)
}

/// Handles one raw JSON-RPC text frame; returns zero or more serialized frames to send
/// (response + replay notifications).
pub fn handle_json(core: &Arc<CoreService>, session: &mut ConnSession, raw: &str) -> Vec<String> {
    let value: Value = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(e) => {
            return vec![serde_json::to_string(&RpcResponse::err(
                Value::Null,
                RpcError::new(PARSE_ERROR, format!("parse error: {e}")),
            ))
            .unwrap_or_default()];
        }
    };
    if value.is_array() {
        return vec![serde_json::to_string(&RpcResponse::err(
            Value::Null,
            RpcError::new(INVALID_REQUEST, "batch requests are not supported"),
        ))
        .unwrap_or_default()];
    }
    let req: RpcRequest = match serde_json::from_value(value) {
        Ok(r) => r,
        Err(e) => {
            return vec![serde_json::to_string(&RpcResponse::err(
                Value::Null,
                RpcError::new(INVALID_REQUEST, format!("invalid request: {e}")),
            ))
            .unwrap_or_default()];
        }
    };
    if req.jsonrpc != "2.0" || req.method.is_empty() {
        return vec![serde_json::to_string(&RpcResponse::err(
            req.id.unwrap_or(Value::Null),
            RpcError::new(
                INVALID_REQUEST,
                "jsonrpc must be \"2.0\" and method must be non-empty",
            ),
        ))
        .unwrap_or_default()];
    }
    let id = req.id.clone();
    let (result, replay) = dispatch(core, session, &req.method, req.params);
    let mut out = Vec::new();
    // JSON-RPC notifications (no id) get no response, but replay is still delivered.
    if let Some(id) = id {
        let resp = match result {
            Ok(v) => RpcResponse::ok(id, v),
            Err(e) => RpcResponse::err(id, e),
        };
        out.push(serde_json::to_string(&resp).unwrap_or_default());
    }
    out.extend(replay);
    if session.shutdown_requested {
        core.request_shutdown();
    }
    out
}
