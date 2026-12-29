//! JSON-RPC dispatcher, WebSocket server with bearer-token auth, and stdio helpers.

use std::sync::Arc;

use maa_core::{level_rank, AdmittedWrite, CoreService};
use maa_types::automation::AutomationConfig;
use maa_types::event::{EventEnvelope, EventKind, LogRecord};
use maa_types::policy::{GrantRequest, PolicyRequest};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::broadcast;

use crate::discovery::PROTOCOL_VERSION;
use crate::jsonrpc::{
    canonical_error_code, maa_error_to_rpc, notification, RpcError, RpcRequest, RpcResponse,
    INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, PARSE_ERROR,
};

#[derive(Debug, Default)]
pub struct ConnSession {
    pub events_subscribed: bool,
    pub logs_subscribed: bool,
    pub log_min_rank: u8,
    pub kinds: Option<Vec<String>>,
    pub shutdown_requested: bool,
}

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

pub fn kind_name(kind: EventKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_default()
}

pub fn kind_allowed(kinds: &Option<Vec<String>>, kind: EventKind) -> bool {
    match kinds {
        None => true,
        Some(k) if k.is_empty() => true,
        Some(k) => k.iter().any(|x| x == &kind_name(kind)),
    }
}

fn catalog_entry(task_type: &str, display_name: &str, params_schema: Value) -> Value {
    let (capability, consuming, irreversible) =
        match maa_types::task::task_policy_metadata(task_type) {
            Some(meta) => (meta.capability, meta.consuming, meta.irreversible),
            None => ("task:consuming", true, true),
        };
    json!({
        "type": task_type,
        "display_name": display_name,
        "implemented": true,
        "policy_capability": capability,
        "consuming": consuming,
        "irreversible": irreversible,
        "params_schema": params_schema,
    })
}

fn empty_params_schema(description: &str) -> Value {
    json!({
        "type": "object",
        "properties": {},
        "additionalProperties": false,
        "description": description,
    })
}

fn catalog() -> Value {
    let schemas = maa_schema::generate_all();
    let params_schema = schemas
        .get("task-params.schema.json")
        .cloned()
        .unwrap_or(Value::Null);
    Value::Array(vec![
        catalog_entry("StartUp", "开始唤醒 / StartUp", params_schema),
        catalog_entry(
            "Award",
            "任务奖励 / Award（M2 垂直切片，不消耗理智）",
            empty_params_schema("M2 Award slice accepts an empty params object"),
        ),
        catalog_entry(
            "MailInspect",
            "邮件查看 / MailInspect（只读进入邮件列表，不领取）",
            empty_params_schema("M2 MailInspect slice accepts an empty params object"),
        ),
        catalog_entry(
            "MailClaim",
            "邮件领取 / MailClaim（仅人工显式授权 mail:claim 后执行）",
            empty_params_schema("M2 MailClaim slice accepts an empty params object"),
        ),
        catalog_entry(
            "FightInspect",
            "关卡详情查看 / FightInspect（只读识别关卡与代理状态，零点击）",
            empty_params_schema("M2 FightInspect slice accepts an empty params object"),
        ),
        catalog_entry(
            "FightStart",
            "单关作战 / FightStart（仅人工显式授权 fight:start 后执行，单次单关）",
            json!({
                "type": "object",
                "properties": {
                    "max_runs": {
                        "type": "integer",
                        "enum": [1],
                        "default": 1,
                        "description": "Hardening slice supports only 1 (one fixed 1-7 battle per run)"
                    }
                },
                "additionalProperties": false,
                "description": "M2 FightStart hardening slice accepts {} or {\"max_runs\":1}; values >1 or other params are unsupported_capability"
            }),
        ),
        catalog_entry(
            "RecruitInspect",
            "公开招募识别 / RecruitInspect（只读识别槽位与标签，零点击零消耗）",
            empty_params_schema("M2 RecruitInspect slice accepts an empty params object"),
        ),
        catalog_entry(
            "RecruitStart",
            "单槽位招募 / RecruitStart（仅人工显式授权 recruit:start 后执行普通标签单次确认）",
            empty_params_schema("M2 RecruitStart slice accepts an empty params object"),
        ),
        catalog_entry(
            "MallInspect",
            "信用商店识别 / MallInspect（只读识别信用点与商品，零购买零点击）",
            empty_params_schema("M2 MallInspect slice accepts an empty params object"),
        ),
        catalog_entry(
            "MallBuyCredit",
            "信用商店购买 / MallBuyCredit（仅人工显式授权 mall:buy_credit 后用免费信用点单次购买普通商品）",
            empty_params_schema("M2 MallBuyCredit slice accepts an empty params object"),
        ),
        catalog_entry(
            "InfrastInspect",
            "基建概览识别 / InfrastInspect（只读识别房间与状态，零换班零点击）",
            empty_params_schema("M2 InfrastInspect slice accepts an empty params object"),
        ),
        catalog_entry(
            "SanityInspect",
            "理智读取 / SanityInspect（只读，1-7 关卡详情页或大厅，零点击零消耗）",
            empty_params_schema("SanityInspect slice accepts an empty params object"),
        ),
        catalog_entry(
            "AwardInspect",
            "任务奖励读取 / AwardInspect（只读，仅已打开的任务页，零点击不领取）",
            empty_params_schema("AwardInspect slice accepts an empty params object"),
        ),
        catalog_entry(
            "InfrastCollect",
            "基建收取 / InfrastCollect（仅人工授权 infrast:collect 后从已确认通知面板一键收取，不换班不用无人机）",
            empty_params_schema("InfrastCollect slice accepts an empty params object"),
        ),
        catalog_entry(
            "GenericFight",
            "通用代理作战 / GenericFight（多分辨率通用刷图驱动，消耗理智，需人工授权 fight:start）",
            json!({
                "type": "object",
                "properties": {
                    "plan": {"type": "object", "description": "完整 GenericFightPlan 对象（传 plan 时可省略 stage_code/max_runs）"},
                    "stage_code": {"type": "string", "minLength": 1, "description": "关卡代号（如 1-7）"},
                    "max_runs": {"type": "integer", "minimum": 1, "description": "最大作战次数"},
                    "max_sanity_spend": {"type": "integer", "minimum": 0},
                    "min_remaining_sanity": {"type": "integer", "minimum": 0},
                    "allow_medicine": {"type": "boolean"},
                    "max_medicine_uses": {"type": "integer", "minimum": 0},
                    "require_auto_deploy": {"type": "boolean"},
                    "max_ticks": {"type": "integer", "minimum": 1, "maximum": 10000},
                    "poll_interval_ms": {"type": "integer", "minimum": 0, "maximum": 10000}
                },
                "additionalProperties": false
            }),
        ),
        catalog_entry(
            "InfrastShift",
            "基建换班 / InfrastShift（支持社区排班 JSON 导入、多班倒、心情阈值进宿舍与无人机定向加速，需人工授权 infrast:collect）",
            json!({
                "type": "object",
                "properties": {
                    "schedule": {"type": "object", "description": "可选社区标准 MAA/一图流基建排班 JSON"},
                    "shift_index": {"type": "integer", "minimum": 0, "description": "可选显式班次下标（0-based）"},
                    "shift_name": {"type": "string", "description": "可选显式班次名称"},
                    "auto_rotate": {"type": "boolean", "default": true, "description": "无 period 命中时自动按上次记录轮换下一班"},
                    "use_drones": {"type": "boolean", "description": "是否按排班/策略执行无人机加速（false 强制禁用）"},
                    "drone_min": {"type": "integer", "minimum": 0, "maximum": 200, "default": 10},
                    "drone_max_spend": {"type": "integer", "minimum": 1, "maximum": 200, "default": 200},
                    "layout": {"type": "string", "enum": ["243", "153", "252", "333"], "description": "基建布局，省略时随排班自动推断"},
                    "config": {"type": "object", "description": "可选 InfrastShiftConfig，省略时使用默认配置"},
                    "rois": {"type": "object", "description": "可选 1280x720 ROI 校准覆盖"},
                    "room_anchors": {"type": "object", "description": "可选房间锚点覆盖"},
                    "max_ticks": {"type": "integer", "minimum": 1, "maximum": 2000},
                    "poll_interval_ms": {"type": "integer", "minimum": 0, "maximum": 10000}
                },
                "additionalProperties": false
            }),
        ),
        catalog_entry(
            "DailyRun",
            "日常编排 / DailyRun（支持断点续跑的日常计划编排，默认按消耗型 fail-closed）",
            json!({
                "type": "object",
                "required": ["plan"],
                "properties": {
                    "plan": {"type": "object", "description": "显式 DailyPlan 对象（fail-closed：拒绝空参数）"},
                    "checkpoint_id": {"type": "string", "minLength": 1, "description": "可选断点续跑 checkpoint ID"}
                },
                "additionalProperties": false
            }),
        ),
        catalog_entry(
            "RecruitAuto",
            "公开招募自动收发 / RecruitAuto（多槽位收取已完成并按 09:00 派遣普通标签，跳过稀有/高资）",
            json!({
                "type": "object",
                "properties": {
                    "collect_finished": {"type": "boolean", "default": true},
                    "dispatch_empty": {"type": "boolean", "default": true},
                    "max_slots": {"type": "integer", "minimum": 1, "maximum": 4, "default": 4},
                    "allow_lobby_navigation": {"type": "boolean", "default": true}
                },
                "additionalProperties": false
            }),
        ),
        catalog_entry(
            "MallAuto",
            "信用商店自动领信购买 / MallAuto（仅人工授权：领每日信用 + 普通白名单材料多件购买 <=200/500）",
            json!({
                "type": "object",
                "properties": {
                    "claim_daily_credit": {"type": "boolean", "default": true},
                    "max_purchases": {"type": "integer", "minimum": 1, "maximum": 10, "default": 10},
                    "max_unit_price": {"type": "integer", "minimum": 1, "maximum": 200, "default": 200},
                    "max_total_spend": {"type": "integer", "minimum": 1, "maximum": 500, "default": 500},
                    "allow_lobby_navigation": {"type": "boolean", "default": true}
                },
                "additionalProperties": false
            }),
        ),
        catalog_entry(
            "Annihilation",
            "每周剿灭代理 / Annihilation（优先 PRTS 全权委托代理卡，无卡默认安全跳过）",
            json!({
                "type": "object",
                "properties": {
                    "max_runs": {"type": "integer", "minimum": 1, "maximum": 10, "default": 5},
                    "use_proxy_card": {"type": "boolean", "default": true},
                    "allow_full_battle": {"type": "boolean", "default": false},
                    "allow_lobby_navigation": {"type": "boolean", "default": true},
                    "min_remaining_sanity": {"type": "integer", "minimum": 0, "default": 0},
                    "max_ticks": {"type": "integer", "minimum": 1, "maximum": 5000, "default": 600},
                    "poll_interval_ms": {"type": "integer", "minimum": 0, "maximum": 10000, "default": 800}
                },
                "additionalProperties": false
            }),
        ),
    ])
}

fn discover_doc(core: &CoreService) -> Value {
    let schemas = maa_schema::generate_all();
    let mut methods = json!([
        {"name":"control.release","description":"Stop active run, drop queued tasks, release current lease"},
        {"name":"control.status","description":"Current owner and epoch; no credentials"},
        {"name":"control.acquire","description":"Explicit write_key + owner (gui/cli/ai). Trusted takeover needs expected_epoch and stops the old run."},
        {"name": "system.ping", "introduced": "M0", "description": "daemon 存活与版本"},
        {"name": "rpc.discover", "introduced": "M0", "description": "协议自描述：方法列表与 JSON Schema"},
        {"name": "daemon.shutdown", "introduced": "M0", "description": "请求 daemon 优雅退出（需控制权）"},
        {"name": "core.status", "introduced": "M0", "description": "状态快照（state/connection/queue/current_run/seq/last_error）"},
        {"name": "resource.info", "introduced": "M0", "description": "已加载 resource 概要"},
        {"name": "resource.validate", "introduced": "M0", "description": "校验 resource 目录（可传 root 覆盖默认）"},
        {"name": "resource.resolve_task", "introduced": "M0", "description": "解析任务节点的合并视图（algorithm/action/templates）"},
        {"name": "task.catalog", "introduced": "M0", "description": "任务类型目录与参数 schema"},
        {"name": "log.query", "introduced": "M0", "description": "查询日志环形缓冲（已脱敏）"},
        {"name": "trace.last", "introduced": "M0", "description": "最近 NodeTrace（全局递增 seq）"},
        {"name": "events.subscribe", "introduced": "M0", "description": "订阅 event/log 推送并可按 since_seq 补发；logs 可传 {level}"},
        {"name": "events.unsubscribe", "introduced": "M0", "description": "取消订阅"},
        {"name": "config.get", "introduced": "M0", "description": "当前生效配置"},
        {"name": "core.connect", "introduced": "M1-A2", "description": "连接设备（ADB、PC 桌面窗口或测试注入 Mock）；参数 {provider? (\"adb\"|\"pc_window\"), window_title?, input_mode? (\"auto\"|\"background\"|\"foreground\"), adb_path?, address?|serial?, touch_mode?, minitouch_root?}"},
        {"name": "core.disconnect", "introduced": "M1-A2", "description": "断开设备（运行中先 stop 再断开），回到 idle"},
        {"name": "core.screenshot", "introduced": "M1-A2", "description": "抓取一帧并落盘，返回 FrameInfo（frame_id/width/height/path/metadata_path）"},
        {"name": "core.discover_surfaces", "introduced": "M3-PC", "read_only": true, "description": "只读枚举：列出可连接的桌面窗口（provider=pc_window）或 ADB 目标（provider=adb）"},
        {"name": "core.probe_surface", "introduced": "M3-PC", "read_only": true, "description": "只读诊断：检查当前已连接表面（PC 窗口返回 UIPI 提权、截屏耗时、黑屏、黑边裁剪与告警），可选参数 {bench_frames?: 1..=60} 附加连拍基准统计"},
        {"name": "core.dump_blackbox", "introduced": "M3-PC", "read_only": true, "description": "只读诊断：将当前内存黑匣子关键帧环形缓冲导出到 state_dir/blackbox/，参数 {reason?}"},
        {"name": "task.append", "introduced": "M1-A2", "description": "追加任务到队列 {type, params}（已实现：StartUp / Award / AwardInspect / SanityInspect / MailInspect / MailClaim / FightInspect / FightStart / GenericFight / RecruitInspect / RecruitStart / MallInspect / MallBuyCredit / InfrastInspect / InfrastCollect / InfrastShift / DailyRun；拒绝 start_game_enabled=true、账号切换、Mission→请用 Award；通用 Fight / 通用 Recruit / 通用 Mall / 通用 Infrast 仍 unsupported）"},
        {"name": "task.update", "introduced": "M1-A2", "description": "更新 pending 任务参数 {task_id, params}"},
        {"name": "task.remove", "introduced": "M1-A2", "description": "移除 pending 任务 {task_id}"},
        {"name": "task.list", "introduced": "M1-A2", "description": "查看任务队列"},
        {"name": "task.start", "introduced": "M1-A2", "description": "启动队列中第一个 pending 任务，返回 run_id 与 trace.jsonl 路径"},
        {"name": "task.pause", "introduced": "M1-A2", "description": "请求暂停，在下一个决策边界生效（paused 事件）"},
        {"name": "task.resume", "introduced": "M1-A2", "description": "从暂停边界继续运行"},
        {"name": "task.stop", "introduced": "M1-A2", "description": "停止当前运行并等待回到 connected（≤2s）"},
        {"name": "trace.query", "introduced": "M1-A2", "description": "按 run_id/task_id/node/since_seq/limit 查询 NodeTrace，返回含 run_summary 的自足 JSON；tail=true 取最近 limit 条；query 内含 matched_total/returned/has_more/next_since_seq 分页信息"},
        {"name": "frame.get", "introduced": "M1-A2", "description": "按 frame_id 取帧或按实际像素 roi 裁剪，返回 FrameInfo（path/crop_path/roi/可 base64）"},
        {"name": "config.patch", "introduced": "M1-A2", "description": "运行时校验并应用配置补丁 {patch}，返回完整 CoreConfig"}
    ]);
    // M2 additions live in a second literal: one giant json! hits the macro recursion limit.
    let extra = json!([
        {"name":"control.kill_switch","introduced":"M2-MCP","read_only":false,"needs_lease":false,"description":"Kill switch: disable direct input, stop the AI-owned run, drop its pending tasks, revoke the AI lease; AI cannot re-acquire until daemon restart. Only removes privileges, so no lease is required."},
        {"name": "trace.runs", "introduced": "M2-UX", "read_only": true, "description": "已保留运行的 RunSummary 列表（新→旧），参数 {limit?=20, ≤200}；用于选择 run_id，无需翻 trace.jsonl",
         "params": {"type":"object","properties":{"limit":{"type":"integer","minimum":1,"maximum":200}},"additionalProperties":false},
         "result": {"type":"array","items":{"$ref":"run-summary.schema.json"}}},
        {"name": "input.tap", "introduced": "M2-MCP", "direct_input": true, "description": "直写：点击实际帧像素坐标 {x,y}；需 daemon 以 --direct-input 启动且持有租约；运行中拒绝；返回 dispatch_status=accepted、verification=unknown（需自行 observe 验证）",
         "params": {"type":"object","required":["x","y"],"properties":{"x":{"type":"integer","minimum":0},"y":{"type":"integer","minimum":0}}}},
        {"name": "input.swipe", "introduced": "M2-MCP", "direct_input": true, "description": "直写：滑动 {x1,y1,x2,y2,duration_ms?=300}（duration clamp 50..5000）；约束同 input.tap",
         "params": {"type":"object","required":["x1","y1","x2","y2"],"properties":{"x1":{"type":"integer"},"y1":{"type":"integer"},"x2":{"type":"integer"},"y2":{"type":"integer"},"duration_ms":{"type":"integer","minimum":1}}}},
        {"name": "observe.screenshot", "introduced": "M2-UX", "read_only": true, "description": "只读诊断抓帧：无需租约，不点击/不滑动/不改队列，失败不改变 core 状态；运行中拒绝（请用 trace 帧 + frame.get）；全局限流 2000 ms，超限返回 Busy + context.reason_code=observe_rate_limited/retry_after_ms",
         "params": {"type":"object","properties":{},"additionalProperties":false},
         "result": {"$ref":"frame-info.schema.json"}},
        {"name":"policy.status","introduced":"P0-A","read_only":true,"description":"Capability modes, auto_allow grants, remaining budgets and recent redacted audit"},
        {"name":"policy.grant","introduced":"P0-A","needs_lease":true,"human_only":true,"description":"Create bounded auto_allow grant: capability/subject/scope/budget/conditions/ttl/run_id; AI cannot self-elevate"},
        {"name":"policy.revoke","introduced":"P0-A","needs_lease":true,"human_only":true,"description":"Immediately revoke grant by id"},
        {"name":"diagnosis.export","introduced":"P0-B","read_only":true,"capability":"export_bundle","description":"Export redacted trace/log/schema/resource/ROI/policy diagnostic bundle; no pixels or credentials"},
        {"name":"control.coop_grant","introduced":"P0-SEC","needs_lease":true,"human_only":true,"description":"Human GUI only: issue a CoopGrant {grantee?=ai, allowed_caps?=[input:tap,input:swipe], max_actions?=1, ttl_seconds?=300 (max 1800)} bound to current lease epoch; any takeover/revoke/expiry/kill switch invalidates it"},
        {"name":"control.coop_revoke","introduced":"P0-SEC","read_only":false,"needs_lease":false,"description":"Revoke the active CoopGrant immediately (no lease required; removal of privileges only)"},
        {"name":"control.coop_status","introduced":"P0-SEC","read_only":true,"needs_lease":false,"description":"Active CoopGrant status (redacted; no tokens or keys)"},
        {"name":"automation.status","introduced":"P1","read_only":true,"description":"Default-off automation config, schedules, local next-shift countdown and last webhook delivery; read_only_status_endpoint is reported as not_implemented"},
        {"name":"automation.configure","introduced":"P1","needs_lease":true,"description":"Configure bounded ADB reconnect / notification / local or UTC StartUp|Award|InfrastCollect|InfrastShift schedules; capability config:write; never bypasses lease or Policy"},
        {"name":"automation.test_webhook","introduced":"P1","needs_lease":true,"description":"Send a redacted loopback/private HTTP test battle-report webhook; capability config:write"},
        {"name":"infrast.preview_shift","introduced":"P2","read_only":true,"description":"Strictly read-only InfrastShift dry-run preview (zero clicks, no lease required); optionally reads passive drone count when connected on RIIC overview"}
    ]);
    if let (Some(list), Value::Array(more)) = (methods.as_array_mut(), extra) {
        list.extend(more);
    }
    let not_implemented: Vec<Value> = Vec::new();
    json!({
        "protocol_version": PROTOCOL_VERSION,
        "daemon": {"name": "maad", "version": core.version()},
        "methods": methods,
        "control":{"default":"read_only","writes":WRITES,"cache":"4096 per epoch, no eviction; rotate with expected_epoch",
        "params._control":{"type":"object","required":["lease_id","epoch","command_id"],"properties":{"lease_id":{"type":"string"},"epoch":{"type":"integer"},"command_id":{"type":"string","minLength":1,"maxLength":128},"coop_grant":{"type":"string","description":"Optional CoopGrant id issued by the human GUI; only valid for direct input.tap/input.swipe while GUI holds the lease"},"grantee":{"type":"string","enum":["ai","automation"],"default":"ai"}}},
        "coop_grant":{"methods":["control.coop_grant","control.coop_revoke","control.status"],"default_ttl_seconds":300,"max_ttl_seconds":1800,"allowed_caps":["input:tap","input:swipe"],"description":"Human GUI only: issue a short-lived bounded grant for AI/automation direct input; any takeover/rotation/revoke/kill switch invalidates it"},
        "ai":["control.release","task.append","task.start","task.pause","task.resume","task.stop","core.screenshot"],
        "ai_optional":{"input.tap":"daemon --direct-input + active CoopGrant","input.swipe":"daemon --direct-input + active CoopGrant","config.patch":"daemon --ai-allow-config-patch"},
        "direct_input":{"methods":["input.tap","input.swipe"],"enable":"daemon start flag --direct-input only (no RPC can enable)","disable":"control.kill_switch (any authenticated client, no lease)","status":"control.status.direct_input / kill_switch"},
        "read_only_observe":{"methods":["observe.screenshot"],"min_interval_ms":maa_core::OBSERVE_MIN_INTERVAL.as_millis() as u64,"requires":"connected device, no active run","never":["click","swipe","task control","connect/reconnect","core state change"]}},
        "not_implemented": not_implemented,
        "schemas": schemas,
    })
}

pub use crate::jsonrpc::WRITES;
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
            let since = opt_u64(&m, "since_seq")?;
            let limit = opt_u64(&m, "limit")?.map(|v| v as usize);
            let tail = opt_bool(&m, "tail")?.unwrap_or(false);
            let result = core
                .trace_query_page(run_id, task_id, node, since, limit, tail)
                .map_err(|e| maa_error_to_rpc(&e))?;
            Ok(serde_json::to_value(result).unwrap_or(Value::Null))
        }
        "trace.runs" => {
            let m = parse_params_obj(&params)?;
            let limit = opt_u64(&m, "limit")?.map(|v| v as usize);
            Ok(serde_json::to_value(core.trace_runs(limit)).unwrap_or(Value::Null))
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
            Ok(core
                .automation()
                .configure(core, config, &owner)
                .map_err(|e| maa_error_to_rpc(&e))?)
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
        "diagnosis.export" => {
            core.policy()
                .enforce(&PolicyRequest {
                    capability: "export_bundle".into(),
                    actor: "read_client".into(),
                    source: "diagnosis_export".into(),
                    ..PolicyRequest::default()
                })
                .map_err(|e| maa_error_to_rpc(&e))?;
            Ok(core
                .export_diagnostic_bundle(params["run_id"].as_str(), params["out"].as_str())
                .map_err(|e| RpcError::new(-32000, e))?)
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

/// Serialized log notification helper.
pub fn log_notification(rec: &LogRecord) -> String {
    notification("log", serde_json::to_value(rec).unwrap_or(Value::Null))
}

/// Serialized event notification helper.
pub fn event_notification(ev: &EventEnvelope) -> String {
    notification("event", serde_json::to_value(ev).unwrap_or(Value::Null))
}

type WsSink = futures_util::stream::SplitSink<
    tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
    tokio_tungstenite::tungstenite::Message,
>;

async fn send_text(sink: &mut WsSink, text: String) -> Result<(), ()> {
    use futures_util::SinkExt;
    sink.send(tokio_tungstenite::tungstenite::Message::Text(text))
        .await
        .map_err(|_| ())
}

const MAX_WS_MESSAGE_BYTES: usize = crate::http::MAX_BODY_BYTES;
const MAX_WS_FRAME_BYTES: usize = crate::http::MAX_BODY_BYTES;
const MAX_WS_CONNECTIONS: usize = crate::http::DEFAULT_MAX_CONCURRENT_CONNECTIONS;
const MAX_PENDING_WS_REQUESTS: usize = 64;

#[allow(clippy::field_reassign_with_default)]
fn ws_server_config() -> tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
    let mut cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
    cfg.max_message_size = Some(MAX_WS_MESSAGE_BYTES);
    cfg.max_frame_size = Some(MAX_WS_FRAME_BYTES);
    cfg
}

async fn recv_opt<T: Clone>(
    rx: &mut Option<broadcast::Receiver<T>>,
) -> Result<T, broadcast::error::RecvError> {
    match rx.as_mut() {
        Some(r) => r.recv().await,
        None => std::future::pending().await,
    }
}

fn sync_subscriptions(
    core: &CoreService,
    session: &ConnSession,
    ev_rx: &mut Option<broadcast::Receiver<EventEnvelope>>,
    log_rx: &mut Option<broadcast::Receiver<LogRecord>>,
    active_kinds: &mut Option<Vec<String>>,
    active_log_min_rank: &mut u8,
) {
    if session.events_subscribed {
        if ev_rx.is_none() {
            *ev_rx = Some(core.subscribe_events());
        }
        *active_kinds = session.kinds.clone();
    } else {
        *ev_rx = None;
        *active_kinds = None;
    }
    if session.logs_subscribed {
        if log_rx.is_none() {
            *log_rx = Some(core.subscribe_logs());
        }
        *active_log_min_rank = session.log_min_rank;
    } else {
        *log_rx = None;
        *active_log_min_rank = 0;
    }
}

fn spawn_rpc_blocking(
    core: &Arc<CoreService>,
    session: &mut ConnSession,
    text: String,
) -> tokio::task::JoinHandle<(ConnSession, Vec<String>)> {
    let core_for_blocking = Arc::clone(core);
    let mut sess = std::mem::take(session);
    tokio::task::spawn_blocking(move || {
        let outs = handle_json(&core_for_blocking, &mut sess, text.as_str());
        (sess, outs)
    })
}

async fn ws_connection(
    core: Arc<CoreService>,
    stream: tokio::net::TcpStream,
    token: String,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    use futures_util::{SinkExt, StreamExt};
    use std::collections::VecDeque;
    use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
    use tokio_tungstenite::tungstenite::http::StatusCode;
    use tokio_tungstenite::tungstenite::Message;

    let expected = format!("Bearer {token}");
    let callback = move |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
        let ok = req
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| crate::http::constant_time_eq(v.as_bytes(), expected.as_bytes()));
        if ok {
            Ok(resp)
        } else {
            Err(tokio_tungstenite::tungstenite::http::Response::builder()
                .status(StatusCode::UNAUTHORIZED)
                .body(Some(
                    "unauthorized: missing or invalid bearer token".to_string(),
                ))
                .unwrap_or_else(|_| ErrorResponse::new(Some("unauthorized".to_string()))))
        }
    };
    let ws = match tokio_tungstenite::accept_hdr_async_with_config(
        stream,
        callback,
        Some(ws_server_config()),
    )
    .await
    {
        Ok(ws) => ws,
        Err(e) => {
            core.push_log(
                "warn",
                "maa-ipc",
                format!("ws handshake rejected: {e}"),
                json!({}),
            );
            return;
        }
    };
    if *shutdown.borrow() {
        return;
    }
    let (mut sink, mut rx) = ws.split();
    let mut session = ConnSession::default();
    let mut ev_rx: Option<broadcast::Receiver<EventEnvelope>> = None;
    let mut log_rx: Option<broadcast::Receiver<LogRecord>> = None;
    let mut active_kinds: Option<Vec<String>> = None;
    let mut active_log_min_rank: u8 = 0;
    let mut pending_rpc: Option<tokio::task::JoinHandle<(ConnSession, Vec<String>)>> = None;
    let mut pending_texts: VecDeque<String> = VecDeque::new();
    loop {
        // If a shutdown RPC (or external signal) flips the watch while its own response is
        // still being produced off-thread, drain that pending RPC and flush the response
        // before closing the socket; closing first drops the TCP stream without a close
        // handshake and clients observe ResetWithoutClosingHandshake.
        if *shutdown.borrow() && pending_rpc.is_none() {
            break;
        }
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || (*shutdown.borrow() && pending_rpc.is_none()) {
                    break;
                }
            }
            rpc_res = async {
                match pending_rpc.as_mut() {
                    Some(h) => h.await,
                    None => std::future::pending().await,
                }
            }, if pending_rpc.is_some() => {
                pending_rpc = None;
                match rpc_res {
                    Ok((next_session, outs)) => {
                        session = next_session;
                        sync_subscriptions(
                            &core,
                            &session,
                            &mut ev_rx,
                            &mut log_rx,
                            &mut active_kinds,
                            &mut active_log_min_rank,
                        );
                        for o in outs {
                            if send_text(&mut sink, o).await.is_err() { return; }
                        }
                        if session.shutdown_requested || *shutdown.borrow() {
                            break;
                        }
                        if let Some(next_text) = pending_texts.pop_front() {
                            pending_rpc = Some(spawn_rpc_blocking(&core, &mut session, next_text));
                        }
                    }
                    Err(e) => {
                        core.push_log(
                            "error",
                            "maa-ipc",
                            format!("ws blocking handler failed: {e}"),
                            json!({}),
                        );
                        return;
                    }
                }
            }
            msg = rx.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        let text_owned = text.to_string();
                        if pending_rpc.is_none() {
                            pending_rpc = Some(spawn_rpc_blocking(&core, &mut session, text_owned));
                        } else if pending_texts.len() < MAX_PENDING_WS_REQUESTS {
                            pending_texts.push_back(text_owned);
                        } else {
                            core.push_log(
                                "warn",
                                "maa-ipc",
                                "ws pending request queue overflow; closing connection",
                                json!({}),
                            );
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        if sink.send(Message::Pong(p)).await.is_err() { return; }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
            ev = recv_opt(&mut ev_rx), if ev_rx.is_some() => {
                match ev {
                    Ok(ev) => {
                        if kind_allowed(&active_kinds, ev.kind)
                            && send_text(&mut sink, event_notification(&ev)).await.is_err()
                        {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        let _ = send_text(&mut sink, notification("event", json!({"kind": "lagged", "missed": n}))).await;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            lg = recv_opt(&mut log_rx), if log_rx.is_some() => {
                match lg {
                    Ok(rec) => {
                        if level_rank(&rec.level) >= active_log_min_rank
                            && send_text(&mut sink, log_notification(&rec)).await.is_err()
                        {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        let _ = send_text(
                            &mut sink,
                            notification("log", json!({"kind": "lagged", "missed": n})),
                        )
                        .await;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}

/// Serves WS connections on an already-bound loopback listener until `shutdown` flips to true.
pub async fn serve_ws(
    core: Arc<CoreService>,
    listener: TcpListener,
    token: String,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let conn_slots = Arc::new(tokio::sync::Semaphore::new(MAX_WS_CONNECTIONS));
    if *shutdown.borrow() {
        return Ok(());
    }
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() { break; }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _peer)) => {
                        let Ok(permit) = conn_slots.clone().try_acquire_owned() else {
                            core.push_log(
                                "warn",
                                "maa-ipc",
                                "ws connection limit reached; rejecting client",
                                json!({}),
                            );
                            drop(stream);
                            continue;
                        };
                        let core = core.clone();
                        let token = token.clone();
                        let sd = shutdown.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            ws_connection(core, stream, token, sd).await;
                        });
                    }
                    Err(e) => {
                        core.push_log("warn", "maa-ipc", format!("accept failed: {e}"), json!({}));
                    }
                }
            }
        }
    }
    Ok(())
}

/// Runs the stdio (NDJSON) loop until EOF or `daemon.shutdown`.
pub async fn serve_stdio(core: Arc<CoreService>) -> anyhow::Result<()> {
    serve_stdio_io(
        core,
        tokio::io::BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
    )
    .await
}

async fn write_ndjson_line<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    line: &str,
) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    writer.write_all(line.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await
}

async fn serve_stdio_io<R, W>(
    core: Arc<CoreService>,
    reader: R,
    mut writer: W,
) -> anyhow::Result<()>
where
    R: tokio::io::AsyncBufRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let mut shutdown = core.shutdown_rx();
    if *shutdown.borrow() {
        return Ok(());
    }
    let mut lines = reader.lines();
    let mut session = ConnSession::default();
    let mut ev_rx: Option<broadcast::Receiver<EventEnvelope>> = None;
    let mut log_rx: Option<broadcast::Receiver<LogRecord>> = None;
    let mut active_kinds: Option<Vec<String>> = None;
    let mut active_log_min_rank: u8 = 0;
    loop {
        if *shutdown.borrow() || core.is_shutdown_requested() {
            break;
        }
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            next = lines.next_line() => {
                let Some(line) = next? else {
                    break;
                };
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let line_owned = line.to_string();
                let (sess_back, outs) = spawn_rpc_blocking(&core, &mut session, line_owned)
                    .await
                    .map_err(|e| anyhow::anyhow!("stdio rpc dispatch task failed: {e}"))?;
                session = sess_back;
                sync_subscriptions(
                    &core,
                    &session,
                    &mut ev_rx,
                    &mut log_rx,
                    &mut active_kinds,
                    &mut active_log_min_rank,
                );
                for o in outs {
                    writer.write_all(o.as_bytes()).await?;
                    writer.write_all(b"\n").await?;
                }
                writer.flush().await?;
                if session.shutdown_requested || core.is_shutdown_requested() {
                    break;
                }
            }
            ev = recv_opt(&mut ev_rx), if ev_rx.is_some() => {
                match ev {
                    Ok(ev) => {
                        if kind_allowed(&active_kinds, ev.kind) {
                            write_ndjson_line(&mut writer, &event_notification(&ev)).await?;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        write_ndjson_line(
                            &mut writer,
                            &notification("event", json!({"kind": "lagged", "missed": n})),
                        )
                        .await?;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            lg = recv_opt(&mut log_rx), if log_rx.is_some() => {
                match lg {
                    Ok(rec) => {
                        if level_rank(&rec.level) >= active_log_min_rank {
                            write_ndjson_line(&mut writer, &log_notification(&rec)).await?;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        write_ndjson_line(
                            &mut writer,
                            &notification("log", json!({"kind": "lagged", "missed": n})),
                        )
                        .await?;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_covers_all_policy_metadata_tasks_including_pc_live_drivers() {
        let entries = catalog();
        let list = entries.as_array().expect("catalog must be JSON array");
        let types: std::collections::HashSet<&str> = list
            .iter()
            .filter_map(|e| e.get("type").and_then(Value::as_str))
            .collect();

        for required in [
            "GenericFight",
            "InfrastShift",
            "DailyRun",
            "SanityInspect",
            "AwardInspect",
            "InfrastCollect",
        ] {
            assert!(types.contains(required), "catalog missing {required}");
        }

        for meta in maa_types::task::TASK_POLICY_METADATA {
            // `Mission` is intentionally rejected as a legacy alias for `Award`.
            if meta.task_type == "Mission" {
                continue;
            }
            assert!(
                types.contains(meta.task_type),
                "catalog out of sync with TASK_POLICY_METADATA: missing {}",
                meta.task_type
            );
        }
    }
}

#[cfg(test)]
mod wave1_ws_log_rx_tests {
    use super::*;

    #[tokio::test]
    async fn f_p1_24_log_channel_closed_breaks_select_loop_cleanly() {
        let (tx, mut log_rx) = broadcast::channel::<LogRecord>(4);
        drop(tx);
        let mut iterations = 0usize;
        loop {
            iterations += 1;
            assert!(iterations <= 2, "log_rx closed caused busy spin");
            match log_rx.recv().await {
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
        assert_eq!(iterations, 1);
    }
}

#[cfg(test)]
mod w3_server_tests {
    use super::*;
    use std::time::Duration;

    fn make_test_core() -> (tempfile::TempDir, Arc<CoreService>) {
        let dir = tempfile::tempdir().unwrap();
        let res_dir = dir.path().join("resource");
        std::fs::create_dir_all(res_dir.join("tasks")).unwrap();
        std::fs::create_dir_all(res_dir.join("template")).unwrap();
        let ocr = res_dir.join("PaddleOCR");
        std::fs::create_dir_all(ocr.join("det")).unwrap();
        std::fs::create_dir_all(ocr.join("rec")).unwrap();
        std::fs::write(ocr.join("det/inference.onnx"), b"x").unwrap();
        std::fs::write(ocr.join("det/version.txt"), "d\n").unwrap();
        std::fs::write(ocr.join("rec/inference.onnx"), b"x").unwrap();
        std::fs::write(ocr.join("rec/keys.txt"), "a\n").unwrap();
        std::fs::write(ocr.join("rec/version.txt"), "r\n").unwrap();
        std::fs::write(res_dir.join("ocr_config.json"), "{}\n").unwrap();
        std::fs::write(res_dir.join("tasks/fixture.json"), "{}").unwrap();

        let mut cfg = maa_types::config::CoreConfig::default();
        cfg.trace.trace_dir = Some(dir.path().join("state").to_string_lossy().into_owned());
        cfg.ocr.preload = false;
        let validation = maa_resource::validate(&res_dir, maa_resource::ClientVariant::Cn, None);
        let resources =
            maa_resource::ResourceSet::load(&res_dir, maa_resource::ClientVariant::Cn, None)
                .unwrap();
        let core = CoreService::new(cfg, resources, validation, None);
        (dir, core)
    }

    async fn connect_ws(
        addr: std::net::SocketAddr,
        token: &str,
    ) -> Result<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        tokio_tungstenite::tungstenite::Error,
    > {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut req = format!("ws://{addr}/rpc").into_client_request().unwrap();
        req.headers_mut()
            .insert("Authorization", format!("Bearer {token}").parse().unwrap());
        let (ws, _) = tokio_tungstenite::connect_async(req).await?;
        Ok(ws)
    }

    #[tokio::test]
    async fn f_p2_115_ws_rejects_oversized_message_and_enforces_connection_cap() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;

        let (_dir, core) = make_test_core();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (sd_tx, sd_rx) = tokio::sync::watch::channel(false);
        let srv = tokio::spawn(serve_ws(core, listener, "secret".to_string(), sd_rx));

        // Oversized text message must be rejected by WebSocketConfig limit.
        let mut ws = connect_ws(addr, "secret").await.unwrap();
        let huge = "a".repeat(MAX_WS_MESSAGE_BYTES + 1024);
        let _ = ws.send(Message::Text(huge)).await;
        let next = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("server must close oversized WS client");
        assert!(
            matches!(next, None | Some(Err(_)) | Some(Ok(Message::Close(_)))),
            "expected close/error on oversized frame, got {next:?}"
        );
        drop(ws);

        // Concurrent connection cap: open MAX_WS_CONNECTIONS, verify the next is rejected.
        let mut conns = Vec::with_capacity(MAX_WS_CONNECTIONS);
        for _ in 0..MAX_WS_CONNECTIONS {
            conns.push(connect_ws(addr, "secret").await.unwrap());
        }
        let extra = tokio::time::timeout(Duration::from_secs(2), connect_ws(addr, "secret"))
            .await
            .expect("rejected connection must not hang");
        assert!(
            extra.is_err(),
            "connection beyond MAX_WS_CONNECTIONS must fail"
        );

        conns.pop();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let reopened = tokio::time::timeout(Duration::from_secs(2), connect_ws(addr, "secret"))
            .await
            .unwrap();
        assert!(reopened.is_ok(), "dropping one connection must free a slot");

        let _ = sd_tx.send(true);
        drop(conns);
        drop(reopened);
        let _ = tokio::time::timeout(Duration::from_secs(2), srv).await;
    }

    #[tokio::test]
    async fn f_p2_116_ws_no_stale_lagged_before_subscribe() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;

        let (_dir, core) = make_test_core();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (sd_tx, sd_rx) = tokio::sync::watch::channel(false);
        let srv = tokio::spawn(serve_ws(
            Arc::clone(&core),
            listener,
            "secret".to_string(),
            sd_rx,
        ));

        let mut ws = connect_ws(addr, "secret").await.unwrap();
        // Push many logs before client subscribes; lazy subscription must not emit lagged.
        for i in 0..600 {
            core.push_log("info", "test", format!("pre-sub log {i}"), json!({}));
        }
        let since_seq = core
            .events_since(Some(0), None)
            .last()
            .map(|e| e.seq)
            .unwrap_or(0);
        let sub_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "events.subscribe",
            "params": {"since_seq": since_seq, "logs": {"level": "info"}}
        });
        ws.send(Message::Text(sub_req.to_string())).await.unwrap();
        let ack_frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let ack: Value = serde_json::from_str(ack_frame.to_text().unwrap()).unwrap();
        assert_eq!(ack["id"], 1);
        assert_eq!(ack["result"]["subscribed"], true);

        core.push_log("info", "test", "live-after-sub", json!({}));
        let live_frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let live: Value = serde_json::from_str(live_frame.to_text().unwrap()).unwrap();
        assert_eq!(live["method"], "log");
        assert_ne!(live["params"]["kind"], "lagged");
        assert_eq!(live["params"]["message"], "live-after-sub");

        let _ = sd_tx.send(true);
        drop(ws);
        let _ = tokio::time::timeout(Duration::from_secs(2), srv).await;
    }

    #[test]
    fn f_p2_117_events_subscribe_rejects_invalid_kinds_and_logs_level() {
        let (_dir, core) = make_test_core();
        let mut session = ConnSession::default();

        let (res_bad_kind, _) = dispatch(
            &core,
            &mut session,
            "events.subscribe",
            json!({"kinds": ["state.changed", 42]}),
        );
        assert_eq!(res_bad_kind.unwrap_err().code, INVALID_PARAMS);

        let (res_bad_level, _) = dispatch(
            &core,
            &mut session,
            "events.subscribe",
            json!({"logs": {"level": 123}}),
        );
        assert_eq!(res_bad_level.unwrap_err().code, INVALID_PARAMS);

        let (res_null_level, _) = dispatch(
            &core,
            &mut session,
            "events.subscribe",
            json!({"logs": {"level": null}}),
        );
        let ok = res_null_level.expect("null logs.level should remain valid");
        assert_eq!(ok["log_min_level_rank"], 0);
    }

    #[tokio::test]
    async fn f_p2_118_serve_stdio_pushes_logs_and_exits_on_shutdown() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (_dir, core) = make_test_core();
        let (mut stdin_tx, stdin_rx) = tokio::io::duplex(4096);
        let (stdout_tx, stdout_rx) = tokio::io::duplex(4096);

        let task = tokio::spawn(serve_stdio_io(
            Arc::clone(&core),
            BufReader::new(stdin_rx),
            stdout_tx,
        ));
        let mut out_lines = BufReader::new(stdout_rx).lines();

        let since_seq = core
            .events_since(Some(0), None)
            .last()
            .map(|e| e.seq)
            .unwrap_or(0);
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "events.subscribe",
            "params": {"since_seq": since_seq, "logs": {"level": "info"}}
        });
        stdin_tx
            .write_all(format!("{req}\n").as_bytes())
            .await
            .unwrap();
        let ack_line = tokio::time::timeout(Duration::from_secs(2), out_lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let ack: Value = serde_json::from_str(&ack_line).unwrap();
        assert_eq!(ack["result"]["subscribed"], true);

        core.push_log("info", "stdio-test", "hello-stdio", json!({}));
        let log_line = tokio::time::timeout(Duration::from_secs(2), out_lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let log_msg: Value = serde_json::from_str(&log_line).unwrap();
        assert_eq!(log_msg["method"], "log");
        assert_eq!(log_msg["params"]["message"], "hello-stdio");

        // Keep stdin_tx open; external shutdown must still terminate serve_stdio_io promptly.
        core.request_shutdown();
        let res = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("serve_stdio_io must exit on external shutdown")
            .unwrap();
        assert!(res.is_ok());
        drop(stdin_tx);
    }

    #[test]
    fn f_p2_119_catalog_entry_fails_closed_for_unknown_task() {
        let entry = catalog_entry("__UnknownTask__", "Unknown", json!({}));
        assert_eq!(entry["policy_capability"], "task:consuming");
        assert_eq!(entry["consuming"], true);
        assert_eq!(entry["irreversible"], true);
        assert_eq!(entry["implemented"], true);
    }
}
