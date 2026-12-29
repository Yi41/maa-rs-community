//! Task catalog definitions and JSON parameter schemas.

use serde_json::{json, Value};

pub(super) fn catalog_entry(task_type: &str, display_name: &str, params_schema: Value) -> Value {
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

pub(super) fn catalog() -> Value {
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
