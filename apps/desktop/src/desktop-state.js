// maa-rs desktop console shared state, constants, formatting & parameter builders.
// Pure classic global-scope script (loaded before desktop-render.js and main.js).
// Token / write_key / lease_id stay in the Rust backend; this script only sees JSON-RPC
// results and stream frames. Every human-readable label below keeps the raw machine field
// next to it (title / "raw" chip / copy JSON) so AI and human read the same evidence.
const invoke = window.__TAURI__?.core?.invoke;

const $ = (id) => document.getElementById(id);
const esc = (value) =>
  String(value ?? "").replace(/[&<>"']/g, (ch) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[ch]));

const MAX_TRACES = 600;
const MAX_EVENTS = 300;
const ARM_MS = 4000; // two-click confirmation window for destructive takeovers
const RECOMMENDED_DAILY_QUEUE = ["SanityInspect", "Award", "InfrastCollect", "MallInspect"];
const AUTO_FORM_IDS = ["auto-reconnect", "auto-notify", "auto-schedule", "auto-webhook", "auto-time", "auto-task"];

// ------------------------------------------------------------------ readable labels
// Internal codes -> human label. Unknown codes fall through unchanged (never hidden).
const LABELS = {
  // control / admission (denied() reason codes)
  stale_or_missing_lease: "未持有控制权（租约缺失或已被轮换）",
  write_denied: "无写权限",
  lease_held: "控制权被其他客户端持有",
  stale_epoch: "租约 epoch 已过期",
  busy: "daemon 忙，请稍后重试",
  closed: "daemon 正在关闭",
  renew_lease: "本租约命令数已满，请重置租约",
  command_id_conflict: "command_id 冲突",
  stop_not_confirmed: "接管时未能确认停止原任务",
  invalid_control_field: "控制参数无效",
  // read-only observe
  observe_rate_limited: "只读抓帧过于频繁",
  observe_capture_owned_by_task: "运行中由任务占用截图",
  observe_not_connected: "设备未连接",
  // direct write / kill switch
  direct_input_disabled: "直写未开启或已被 kill switch 关闭",
  kill_switch_engaged: "kill switch 已触发，AI 不能再获取控制权",
  direct_input_owned_by_task: "运行中禁止直写",
  point_out_of_bounds: "坐标超出设备画面",
  policy_after_lease: "策略只能在 daemon 启动时设置",
  policy_approval_required: "需要人工批准：可在策略区选择 once/this_run/session/time_window/persistent",
  policy_budget_exhausted: "自动授权预算已用完，回退人工批准",
  policy_condition_failed: "不满足自动授权条件，回退人工批准",
  policy_cooldown: "自动授权冷却中",
  policy_denied: "策略已拒绝（可能来自“拒绝并记住”）",
  // stages / verification
  verified: "已验证",
  unknown: "未验证（缺少后继帧证据）",
  failed: "失败",
  not_applicable: "无需验证",
  accepted: "已下发",
  not_sent: "未下发",
  // decisions
  matched: "命中",
  unmatched: "未命中",
  error: "错误",
  timeout_no_next_matched: "超时：后继节点均未命中",
  unsupported_capability: "不支持的能力",
  // run status
  completed: "完成",
  stopped: "已停止",
  running: "运行中",
  // queue entry states
  pending: "待执行",
  done: "已完成",
  removed: "已移除",
};
const ACTION_LABELS = { DoNothing: "无动作", ClickSelf: "点击命中区", ClickRect: "点击矩形", Swipe: "滑动", Stop: "结束" };
const RECOVERY_LABELS = {
  "Check connection; reconnect if needed and capture a fresh frame before retrying": "检查设备连接；必要时点「连接」恢复，并先截图核对再重试",
  "Inspect core.status and recapture; do not replay clicks": "动作结果未验证：先看状态并重新截图，不要重放点击",
  "Inspect frame.get, candidate thresholds and resource version": "查看失败帧、候选阈值与 resource 版本",
  "No automatic retry": "无需处理（不会自动重试）",
};
const label = (code) => (code == null || code === "" ? "—" : LABELS[code] || String(code));
const chip = (code, cls = "") =>
  code == null || code === "" ? "" : `<span class="chip ${cls}" title="${esc(code)}">${esc(label(code))}</span>`;

const STATE_LABELS = { idle: "空闲", connecting: "连接中", connected: "已连接", running: "运行中", paused: "已暂停", error: "错误" };
const OWNER_LABELS = { gui: "桌面 GUI", cli: "命令行 CLI", ai: "AI 客户端" };
const LEVEL_RANK = { trace: 0, debug: 1, info: 2, warn: 3, warning: 3, error: 4 };

const state = {
  epoch: null,
  authority: null,
  armed: null, // {action, until}
  diagnosisRequest: 0,
  diag: null, // last trace.query result used for the diagnosis panel
  daemon: null,
  status: null,
  tasks: [],
  catalog: [],
  selectedTaskTypes: new Set(["StartUp"]),
  queueFilter: "pending",
  hiddenTaskIds: new Set(),
  runs: [],
  traces: [],
  historyTraces: { runId: null, items: [] },
  traceQueryRequest: 0,
  traceView: "current",
  traceLocked: false,
  followRunId: null,
  traceClearedSeq: 0,
  logs: [],
  logKeep: 500,
  logQuery: "",
  logLevel: "info",
  logPaused: false,
  logsClearedSeq: 0,
  events: [],
  maxLogSeq: 0,
  seenLogs: new Set(),
  seenTraces: new Set(),
  seenEvents: new Set(),
  selectedTraceSeq: null,
  lastEvent: null,
  lastPid: null,
  busy: false,
  pendingOps: new Set(),
  surfaceHint: "",
  pageError: "",
  stream: { connected: false, last_error: null },
  pollingDaemon: false,
  autoStartAttempted: false,
  startingDaemon: false,
  pollingCore: false,
  pollingStream: false,
  pollingConfig: false,
  corePollScheduled: false,
  timers: [],
  tab: "events",
  config: null,
  settingsMsg: { kind: "", text: "" },
  automation: null,
  automationDirty: false,
  lastPolicyAuditSig: null,
  diagnosisExport: "",
  notifiedRuns: new Set(),
};

// ------------------------------------------------------------------ helpers
function fmtTime(ts) {
  if (!ts) return "--:--:--";
  const d = new Date(ts);
  if (Number.isNaN(d.getTime())) return String(ts).slice(11, 19) || String(ts);
  return d.toLocaleTimeString("zh-CN", { hour12: false });
}
function fmtNum(n, digits = 1) {
  return typeof n === "number" && Number.isFinite(n) ? n.toFixed(digits) : "";
}
function shortRun(id) {
  if (!id) return "—";
  const s = String(id);
  return s.length > 14 ? "…" + s.slice(-10) : s;
}
function errText(e) {
  const s = String(e?.message ?? e);
  // Map a bare reason code coming back from the control layer to a readable label.
  for (const code of Object.keys(LABELS)) {
    if (s === code || s.endsWith(": " + code) || s.includes(`"${code}"`)) return `${LABELS[code]}（${code}）`;
  }
  return s;
}
function toast(text, kind = "") {
  const box = $("toasts");
  const el = document.createElement("div");
  el.className = `toast ${kind}`.trim();
  el.textContent = text;
  box.appendChild(el);
  while (box.children.length > 4) box.removeChild(box.firstChild);
  setTimeout(() => el.remove(), kind === "err" ? 7000 : 3500);
}
async function copyText(text, what) {
  try {
    await navigator.clipboard.writeText(text);
    toast(`已复制${what}`, "ok");
  } catch (e) {
    toast(`复制失败：${String(e)}`, "err");
  }
}
function isArmed(action) {
  return state.armed && state.armed.action === action && Date.now() < state.armed.until;
}
function arm(action) {
  state.armed = { action, until: Date.now() + ARM_MS };
  setTimeout(() => {
    if (state.armed && Date.now() >= state.armed.until) {
      state.armed = null;
      updateButtons();
    }
  }, ARM_MS + 50);
}
async function runExclusiveOp(key, fn) {
  if (state.pendingOps.has(key)) return false;
  state.pendingOps.add(key);
  updateButtons();
  try {
    await fn();
    return true;
  } finally {
    state.pendingOps.delete(key);
    updateButtons();
  }
}

// ------------------------------------------------------------------ form / param helpers
function diagnosisText() {
  const r = state.diag;
  const d = r?.diagnostic;
  if (!d) return "";
  const rs = r.run_summary || {};
  const a = d.last_device_action;
  return [
    `run ${rs.run_id} · ${rs.task_type} · ${rs.status}`,
    `last_successful_node: ${d.last_successful_node ?? "-"}`,
    `first_failed_node: ${d.first_failed_node ?? "-"} (seq ${d.failure_seq ?? "-"}) reason_code: ${d.reason_code ?? "-"}`,
    `evidence: ${d.evidence ?? d.branch_reason ?? "-"}`,
    a ? `last_device_action: ${d.last_device_node} dispatch=${a.dispatch_status} verification=${a.verification} ${a.pre_frame_id ?? "?"} -> ${a.post_frame_id ?? "?"}` : "last_device_action: -",
    `candidates: ${(d.candidates || []).map((c) => `${c.target}${c.matched ? "+" : "-"}${c.reason ? `(${c.reason})` : ""}`).join(", ") || "-"}`,
    `recovery: ${d.recovery}`,
    `evidence_missing: ${d.evidence_missing} history_truncated: ${d.history_truncated}`,
  ].join("\n");
}

function readForm() {
  return {
    adbPath: $("cfg-adb-path").value.trim(),
    address: $("cfg-address").value.trim(),
    logLevel: $("cfg-log-level").value,
    rawFrames: $("cfg-keep-frames").value.trim(),
  };
}
function validateForm(f) {
  const errs = [];
  const n = Number(f.rawFrames);
  if (!f.rawFrames || !Number.isInteger(n) || n < 1 || n > 512) errs.push("保留帧数必须是 1 到 512 之间的整数");
  if (/["<>|]/.test(f.adbPath)) errs.push("ADB 路径不能包含引号或 < > | 字符");
  if (f.address && !/^[\w.\-:\[\]]+$/.test(f.address)) errs.push("地址只能包含字母、数字以及 . - : [ ]，例如 127.0.0.1:16384 或 emulator-5554");
  return errs;
}
function formDirty() {
  const cfg = state.config;
  if (!cfg) return false;
  const f = readForm();
  return (
    f.adbPath !== (cfg.connection?.adb_path || "") ||
    f.address !== (cfg.connection?.address || "") ||
    f.logLevel !== (cfg.log_level || "info") ||
    f.rawFrames !== String(cfg.trace?.keep_frames ?? "")
  );
}

function buildGenericFightParams(asFullPlan) {
  const stageCode = ($("gf-stage-code")?.value || "").trim().toUpperCase();
  if (!/^[A-Z0-9]+-[A-Z0-9-]+$/.test(stageCode) || stageCode.length < 3 || stageCode.length > 16) {
    throw new Error("关卡代号格式无效（示例：1-7、CE-6、PR-A-2）");
  }
  const maxRuns = Number($("gf-max-runs")?.value);
  if (!Number.isInteger(maxRuns) || maxRuns < 1 || maxRuns > 999) {
    throw new Error("刷图次数需为 1..999 的整数");
  }
  const minSanity = Number($("gf-min-sanity")?.value || 0);
  if (!Number.isInteger(minSanity) || minSanity < 0) {
    throw new Error("保留理智需为非负整数");
  }
  const requireAuto = $("gf-require-auto") ? !!$("gf-require-auto").checked : true;
  if (!asFullPlan) {
    return {
      stage_code: stageCode,
      max_runs: maxRuns,
      min_remaining_sanity: minSanity,
      require_auto_deploy: requireAuto,
      auto_enable_proxy: requireAuto,
      allow_lobby_navigation: true,
      allow_medicine: false,
      max_medicine_uses: 0,
    };
  }
  return {
    target: { kind: "stage_code", code: stageCode },
    max_runs: maxRuns,
    max_sanity_spend: null,
    max_single_stage_cost: 36,
    min_remaining_sanity: minSanity,
    allow_medicine: false,
    max_medicine_uses: 0,
    require_auto_deploy: requireAuto,
    auto_enable_proxy: requireAuto,
    allow_lobby_navigation: true,
    max_tiny_frames: 10,
    confirm_timeout: { secs: 15, nanos: 0 },
    battle_timeout: { secs: 300, nanos: 0 },
    settle_timeout: { secs: 15, nanos: 0 },
  };
}

function buildDailyRunParams() {
  const boxes = Array.from(document.querySelectorAll("input.daily-step-check"));
  const steps = boxes.map((box) => {
    const kind = box.dataset.step;
    return {
      kind,
      enabled: !!box.checked,
      on_failure: { policy: kind === "start_up" ? "abort_all" : "skip_and_continue" },
    };
  });
  if (!steps.some((s) => s.enabled)) {
    throw new Error("DailyRun 至少需要勾选一个编排步骤");
  }
  const fightEnabled = steps.some((s) => s.kind === "generic_fight" && s.enabled);
  const params = {
    plan: {
      steps,
      fight_plan: fightEnabled ? buildGenericFightParams(true) : null,
      infrast_shift_config: null,
    },
  };
  const ckpt = ($("daily-checkpoint-id")?.value || "").trim();
  if (ckpt) {
    if (!/^[A-Za-z0-9_-]{1,64}$/.test(ckpt)) {
      throw new Error("断点 ID 仅允许 1..64 位字母、数字、'-' 或 '_'");
    }
    params.checkpoint_id = ckpt;
  }
  return params;
}
