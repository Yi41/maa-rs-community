//! `rpc.discover` self-description document.

use maa_core::CoreService;
use serde_json::{json, Value};

use crate::discovery::PROTOCOL_VERSION;
use crate::jsonrpc::WRITES;

pub(super) fn discover_doc(core: &CoreService) -> Value {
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
        {"name":"infrast.preview_shift","introduced":"P2","read_only":true,"description":"Strictly read-only InfrastShift dry-run preview (zero clicks, no lease required); optionally reads passive drone count when connected on RIIC overview"},
        {"name":"profile.list","introduced":"P3-A","read_only":true,"description":"List multi-profile configs (zero credentials), active profile, rotation policy and status"},
        {"name":"profile.upsert","introduced":"P3-A","needs_lease":true,"description":"Create/update a multi-profile config (multi_surface only, forbids credential keys); capability config:write"},
        {"name":"profile.delete","introduced":"P3-A","needs_lease":true,"description":"Delete a non-default inactive profile; capability config:write"},
        {"name":"profile.switch","introduced":"P3-A","needs_lease":true,"description":"Switch active profile, isolated policy ledger and state directory; capability device:connect"},
        {"name":"profile.rotation.preview","introduced":"P3-A","read_only":true,"description":"Read-only zero-click preflight across selected/enabled profiles with rotation_plan_digest"},
        {"name":"profile.rotation.start","introduced":"P3-A","needs_lease":true,"description":"Run enabled/selected profiles strictly sequentially with per-profile grant isolation and revocation; capability task:start"},
        {"name":"profile.rotation.stop","introduced":"P3-A","needs_lease":true,"description":"Abort active sequential profile rotation and stop current task; capability task:stop"},
        {"name":"profile.rotation.status","introduced":"P3-A","read_only":true,"description":"Current or last sequential multi-profile rotation progress and RotationReport"}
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
