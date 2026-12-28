// maa-rs desktop console: attaches to maad through Tauri commands only.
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

// ------------------------------------------------------------------ top / error
function renderError() {
  const errs = [];
  if (state.pageError) errs.push(state.pageError);
  const le = state.status?.last_error;
  if (le) errs.push(`[${le.maa_code || "Error"}${le.retriable ? " · 可重试" : ""}] ${le.message || ""}`);
  if (!state.daemon?.connected && state.daemon?.last_error) errs.push(`daemon: ${state.daemon.last_error}`);
  const box = $("error-banner");
  box.hidden = !errs.length;
  $("error-text").textContent = errs.join("  |  ");
  $("error-text").title = errs.join("\n");
}

function renderStreamPill() {
  const pill = $("stream-pill");
  let cls = "warn";
  let text = "事件流 重连中";
  if (!state.daemon?.connected) text = "事件流 等待 daemon";
  else if (state.stream.connected) {
    cls = "ok";
    text = "事件流 已连接";
  }
  pill.className = `pill ${cls}`;
  pill.textContent = text;
  pill.title = state.stream.last_error ? `events.subscribe: ${state.stream.last_error}` : "events.subscribe 推送流已连接（断线按 event_seq 续传）";
}

function renderTop() {
  const d = state.daemon;
  const setInfo = (text) => {
    $("resource-info").textContent = text;
    $("resource-info").title = text;
  };
  if (!d) {
    $("dot").className = "dot warn";
    $("phase").textContent = "探测中…";
    $("daemon-version").textContent = "daemon —";
    setInfo("resource —");
  } else if (d.connected) {
    $("dot").className = "dot ok";
    $("phase").textContent = "已连接";
    const proto = d.protocol_version != null ? ` (协议 v${d.protocol_version})` : "";
    $("daemon-version").textContent = `daemon ${d.daemon_version || "?"}${proto} · pid ${d.pid ?? "?"}`;
    const r = d.resource || {};
    const ocr = r.ocr || {};
    setInfo(
      `resource ${r.client_variant ?? "?"} · ${r.node_count ?? "?"} 节点 / ${r.template_count ?? "?"} 模板` +
        (r.warnings != null ? ` · ${r.warnings} 警告` : "") +
        (ocr.rec_version ? ` · OCR ${ocr.rec_version}` : ""),
    );
  } else if (d.phase === "no_discovery") {
    $("dot").className = "dot warn";
    $("phase").textContent = "daemon 未运行";
    $("daemon-version").textContent = "等待启动 maad…";
    setInfo("每 2 秒自动探测发现文件");
  } else {
    $("dot").className = "dot err";
    $("phase").textContent = "daemon 不可达";
    $("daemon-version").textContent = `pid ${d.pid ?? "?"}`;
    setInfo("等待 daemon 重启并自动重连…");
  }
  const startDaemonBtn = $("btn-start-daemon");
  if (startDaemonBtn) {
    startDaemonBtn.hidden = !!d?.connected;
    startDaemonBtn.disabled = !!state.startingDaemon;
    startDaemonBtn.textContent = state.startingDaemon ? "启动中…" : "启动 maad";
  }
  renderStreamPill();
  window.MaaDailyUI?.sync?.();
}

// ------------------------------------------------------------------ core / run area
function resolveLastAction(targetRunId) {
  const bySeq = new Map();
  for (const t of state.traces) bySeq.set(t.seq, t);
  if (targetRunId && state.historyTraces.runId === targetRunId) {
    for (const t of state.historyTraces.items) bySeq.set(t.seq, t);
  }
  const pool = [...bySeq.values()].sort((a, b) => a.seq - b.seq);
  let act = null;
  for (let i = pool.length - 1; i >= 0; i--) {
    const t = pool[i];
    if (targetRunId && t.run_id !== targetRunId) continue;
    if (t.stages?.dispatch_status && t.stages.dispatch_status !== "not_sent") {
      act = t;
      break;
    }
  }
  if (act) {
    const s = act.stages;
    let verification = s.verification;
    let postFrameId = s.post_frame_id || null;
    const after = pool.find(
      (row) => row.run_id === act.run_id && row.stages?.follows_dispatch === act.seq,
    );
    if (after) {
      if (!postFrameId && after.frame_id) postFrameId = after.frame_id;
      if (after.stages?.verifies_seq === act.seq) verification = "verified";
    }
    const diagAction = state.diag?.diagnostic?.last_device_action;
    if (
      diagAction &&
      state.diag?.run_summary?.run_id === act.run_id &&
      state.diag.diagnostic.last_device_node === act.node &&
      diagAction.pre_frame_id === s.pre_frame_id
    ) {
      if (diagAction.verification != null) verification = diagAction.verification;
      if (diagAction.post_frame_id) postFrameId = diagAction.post_frame_id;
    }
    return {
      seq: act.seq,
      node: act.node,
      kind: act.action?.kind || null,
      dispatchStatus: s.dispatch_status,
      verification,
      preFrameId: s.pre_frame_id || null,
      postFrameId,
    };
  }
  const diagAction = state.diag?.diagnostic?.last_device_action;
  if (targetRunId && state.diag?.run_summary?.run_id === targetRunId && diagAction) {
    return {
      seq: null,
      node: state.diag.diagnostic.last_device_node || "?",
      kind: null,
      dispatchStatus: diagAction.dispatch_status,
      verification: diagAction.verification,
      preFrameId: diagAction.pre_frame_id || null,
      postFrameId: diagAction.post_frame_id || null,
    };
  }
  return null;
}

function renderLastAction() {
  const la = $("last-action");
  if (!la) return;
  const targetRunId = state.status?.current_run?.run_id || viewRunId();
  const info = resolveLastAction(targetRunId);
  if (!info) {
    la.textContent = "—";
    la.title = "";
    return;
  }
  const mainText = info.kind
    ? `${info.node} · ${ACTION_LABELS[info.kind] || info.kind}`
    : `${info.node}`;
  const verCls =
    info.verification === "verified"
      ? "ok"
      : info.verification === "failed"
        ? "err"
        : "warn";
  la.innerHTML =
    `<span class="last-action-main ellipsis" title="${esc(mainText)}">${esc(mainText)}</span>` +
    `<span class="last-action-badges">${chip(info.dispatchStatus, "small")}${chip(info.verification, `small ${verCls}`)}</span>`;
  const parts = [];
  if (info.seq != null) parts.push(`seq ${info.seq}`);
  parts.push(`dispatch_status=${info.dispatchStatus}`);
  parts.push(`verification=${info.verification}`);
  if (info.preFrameId || info.postFrameId) {
    parts.push(`${info.preFrameId || "?"} → ${info.postFrameId || "?"}`);
  }
  la.title = parts.join(" · ");
}

function renderCore() {
  const st = state.status?.state || "unknown";
  const badge = $("core-state");
  badge.textContent = st === "unknown" ? "—" : STATE_LABELS[st] || st;
  badge.title = `core.status.state = ${st}`;
  badge.className = `state-badge ${st}`;

  const conn = state.status?.connection;
  if (conn) {
    const dev = conn.device ? ` · ${conn.device.width}×${conn.device.height}` : "";
    const addr = conn.address ? ` · ${conn.address}` : "";
    $("conn-info").textContent = `${conn.state}${dev}${addr}`;
    $("conn-info").title = `${conn.state}${addr}`;
  } else {
    $("conn-info").textContent = "—";
  }

  // ADB lost -> daemon stays in error until the user reconnects. Say so plainly.
  const hint = $("device-hint");
  const devErr = st === "error" || conn?.state === "error";
  if (devErr) {
    const le = state.status?.last_error;
    hint.hidden = false;
    hint.innerHTML =
      `<b>设备连接中断</b>，daemon 停在 error 状态，<b>不会自动重连</b>。` +
      `确认模拟器 / ADB 已恢复后，点击下方「连接」恢复。` +
      (le ? `<div class="small muted" title="${esc(le.message)}">原因：${esc(le.maa_code || "")} ${esc(le.message || "")}</div>` : "");
    $("device-card").open = true;
  } else if (state.surfaceHint) {
    hint.hidden = false;
    hint.textContent = state.surfaceHint;
  } else {
    hint.hidden = true;
    hint.textContent = "";
  }

  const run = state.status?.current_run;
  $("current-run").textContent = run ? `#${run.task_id} ${run.task_type} · ${shortRun(run.run_id)}` : "—";
  $("current-run").title = run ? run.run_id : "";
  $("current-node").textContent = run ? `${run.paused ? "⏸ " : ""}${run.node || "…"}` : "—";
  $("current-node").title = $("current-node").textContent;

  renderLastAction();
  $("last-event").textContent = state.lastEvent ? `#${state.lastEvent.seq} ${state.lastEvent.kind}` : "—";

  renderPolicy();
  renderError();
  updateButtons();
  window.MaaDailyUI?.sync?.();
}

function canWrite() {
  return !!state.daemon?.connected && state.authority?.owner === "gui" && state.epoch === state.authority.epoch;
}

function renderDirectBanner() {
  const a = state.authority;
  const on = !!(a && (a.direct_input || a.ai_config_patch));
  const banner = $("direct-banner");
  banner.hidden = !on;
  if (on) {
    const parts = [];
    if (a.direct_input) parts.push("AI 可直接点击 / 滑动设备（input.tap / input.swipe）");
    if (a.ai_config_patch) parts.push("AI 可修改配置（config.patch）");
    $("direct-text").textContent = parts.join("；") + `。当前控制者：${OWNER_LABELS[a.owner] || a.owner || "无"}。`;
    $("btn-kill-switch").textContent = isArmed("kill") ? "再点一次确认关闭直写" : "关闭直写（kill switch）";
    $("btn-kill-switch").disabled = state.busy || state.pendingOps.has("kill-switch");
  }
  document.body.classList.toggle("direct-on", on);
}

function renderAuthority() {
  renderDirectBanner();
  const a = state.authority;
  const st = state.status?.state || "unknown";
  const running = ["running", "paused"].includes(st);
  const text = $("authority");
  const hint = $("authority-hint");
  const badge = $("authority-badge");
  const take = $("take-control");
  let takeLabel = "获取控制权";
  let takeTitle = "";
  if (!state.daemon?.connected || !a) {
    badge.textContent = "未知";
    badge.className = "state-badge";
    text.textContent = "等待 daemon";
    hint.textContent = "";
  } else if (canWrite()) {
    badge.textContent = "可写";
    badge.className = "state-badge connected";
    text.textContent = `本窗口持有控制权 · epoch ${a.epoch}`;
    hint.textContent = "其他客户端（CLI / AI / 另一个窗口）此时只读。关闭窗口不会停止任务，租约会保留，重开后可接回。";
    takeLabel = isArmed("reset") ? "再点一次确认重置" : "重置租约";
    takeTitle = "轮换 epoch：会停止当前任务并清空待执行";
  } else if (a.owner === "gui") {
    badge.textContent = "只读";
    badge.className = "state-badge paused";
    text.textContent = `已有 GUI 租约 · epoch ${a.epoch}（本窗口未持有）`;
    hint.textContent = running
      ? "任务仍在运行。点「接回 GUI 租约」可直接接回，不会中断任务。"
      : "可能是上次关闭的窗口留下的租约。点「接回 GUI 租约」直接接回。";
    takeLabel = "接回 GUI 租约";
    takeTitle = "同一 owner 重新获取：沿用现有租约，不停止任务、不清空队列";
  } else if (a.owner) {
    badge.textContent = "只读";
    badge.className = "state-badge paused";
    text.textContent = `由 ${OWNER_LABELS[a.owner] || a.owner} 控制 · epoch ${a.epoch}`;
    hint.textContent = "接管会停止对方正在运行的任务并清空待执行队列。";
    takeLabel = isArmed("takeover") ? "再点一次确认接管" : "接管（停止对方任务）";
    takeTitle = "带 expected_epoch 接管：会停止当前任务并清空待执行";
  } else {
    badge.textContent = "只读";
    badge.className = "state-badge idle";
    text.textContent = "无人持有控制权";
    hint.textContent = "获取控制权后才能连接、增删任务、开始/停止和保存设置。只读也能截图诊断。";
  }
  if (state.authority?.closed) hint.textContent = "daemon 正在关闭，不再接受控制。";
  if (a?.kill_switch) hint.textContent = (hint.textContent ? hint.textContent + " " : "") + "kill switch 已触发：直写关闭，AI 写入已撤销（重启 daemon 才能恢复）。";
  take.textContent = takeLabel;
  take.title = takeTitle;
  take.disabled = !state.daemon?.connected || !a || state.busy || !!a.closed;
  $("release-control").hidden = !canWrite();
  $("release-control").disabled = state.busy;
  $("release-control").textContent = isArmed("release") ? "再点一次确认释放" : "停止、清空并释放";
  const coop = a?.coop_grant;
  const coopRow = $("coop-row");
  if (coopRow) {
    const showGrant = canWrite() && !!a?.direct_input && !a?.kill_switch && !coop;
    coopRow.hidden = !(coop || showGrant);
    $("btn-coop-grant").hidden = !showGrant;
    $("btn-coop-revoke").hidden = !coop;
    $("btn-coop-grant").disabled = state.busy;
    $("btn-coop-revoke").disabled = state.busy || state.pendingOps.has("coop-revoke");
    $("coop-text").textContent = coop
      ? `AI 协作授权：${coop.grantee} 剩余 ${coop.remaining}/${coop.max_actions} 次 · 到期 ${coop.expires_at}`
      : "";
  }
  const connected = state.status?.state === "connected";
  const rc = $("recapture");
  rc.disabled = !state.daemon?.connected || state.busy || !connected;
  rc.textContent = canWrite() ? "截图" : "只读截图";
  rc.title = !connected
    ? "需要设备已连接且没有运行中的任务"
    : canWrite()
      ? "core.screenshot（写操作，持有控制权）"
      : "observe.screenshot：只读诊断抓帧，无需租约，限流 2 秒，不改变状态";
}

function updateButtons() {
  renderAuthority();
  const daemonOk = !!state.daemon?.connected;
  const st = state.status?.state || "unknown";
  const busy = state.busy || !canWrite();
  const hasPending = state.tasks.some((t) => t.state === "pending");
  const editable = !["connecting", "running", "paused"].includes(st);

  $("btn-connect").disabled = !daemonOk || busy || ["connected", "connecting", "running", "paused"].includes(st);
  $("btn-disconnect").disabled = !daemonOk || busy || st === "idle" || st === "unknown";
  if ($("btn-probe")) $("btn-probe").disabled = !daemonOk || state.busy || state.pendingOps.has("probe") || st === "idle" || st === "unknown" || st === "running" || st === "paused";
  if ($("btn-bench")) $("btn-bench").disabled = !daemonOk || state.busy || state.pendingOps.has("bench") || st === "idle" || st === "unknown" || st === "running" || st === "paused";
  if ($("btn-blackbox")) $("btn-blackbox").disabled = !daemonOk || state.busy || state.pendingOps.has("blackbox") || st === "idle" || st === "unknown";
  if ($("btn-refresh-windows")) $("btn-refresh-windows").disabled = !daemonOk || state.busy || state.pendingOps.has("refresh-windows");
  if ($("btn-export-diagnosis")) $("btn-export-diagnosis").disabled = !daemonOk || state.busy || state.pendingOps.has("export-diagnosis");
  if ($("refresh")) $("refresh").disabled = state.pendingOps.has("refresh");
  if ($("policy-grant")) $("policy-grant").disabled = !daemonOk || busy || state.pendingOps.has("policy");
  if ($("policy-deny")) $("policy-deny").disabled = !daemonOk || busy || state.pendingOps.has("policy");
  if ($("auto-save")) $("auto-save").disabled = !daemonOk || busy || state.pendingOps.has("auto-save");
  $("btn-add-selected").disabled = !daemonOk || busy || !editable || state.pendingOps.has("add-selected");
  if ($("btn-enqueue-daily-recommended")) {
    $("btn-enqueue-daily-recommended").disabled =
      !daemonOk || busy || !editable || state.pendingOps.has("enqueue-daily-recommended");
  }
  $("btn-refresh-queue").disabled = !daemonOk || state.busy;
  $("btn-remove-pending").disabled = !daemonOk || busy || !editable || !hasPending || state.pendingOps.has("remove-pending");
  $("btn-start").disabled = !daemonOk || busy || st !== "connected" || !hasPending;
  $("btn-pause").disabled = !daemonOk || busy || st !== "running";
  $("btn-resume").disabled = !daemonOk || busy || st !== "paused";
  $("btn-stop").disabled = !daemonOk || busy || !["running", "paused"].includes(st);
  renderSettings();
  window.MaaDailyUI?.sync?.();
  window.MaaDebugUI?.sync?.();
}

// ------------------------------------------------------------------ policy / unattended automation
const AUTO_FORM_IDS = ["auto-reconnect", "auto-notify", "auto-schedule", "auto-webhook", "auto-time", "auto-task"];
function automationFormFocused() {
  const activeId = document.activeElement?.id;
  return !!activeId && AUTO_FORM_IDS.includes(activeId);
}

function renderPolicy() {
  const p = state.status?.policy;
  if (!p) return;
  const active = (p.grants || []).filter((g) => !g.revoked);
  $("policy-summary").textContent = `${active.length} 项授权 · ${(p.recent_audit || []).length} 条审计`;
  $("policy-grants").innerHTML = active.length
    ? `<b>自动授权（剩余预算）</b><ul>${active.slice(0, 12).map((g) => {
        const r = p.remaining?.[g.id] || {};
        return `<li><span class="chip ${g.effect === "auto_deny" ? "err" : "ok"}">${esc(g.effect || "auto_allow")}</span> ${esc(g.capability)} · ${esc(g.subject)} · ${esc(g.scope)} · 剩余 ${esc(r.count ?? "—")} 次${r.cost_units != null ? ` / ${esc(r.cost_units)} cost` : ""} <button class="link" data-revoke="${esc(g.id)}">立即撤销</button><br><span class="muted">${esc(g.id)} · ${esc(g.reason || "")}</span></li>`;
      }).join("")}</ul>`
    : "当前无自动授权。默认：只读/安全任务有界自动；直写、config:write、消耗型动作需要批准。";
  const audit = p.recent_audit || [];
  const auditTop = audit.slice(0, 8);
  const auditSig = JSON.stringify(auditTop);
  if (auditSig !== state.lastPolicyAuditSig) {
    state.lastPolicyAuditSig = auditSig;
    const wasOpen = Boolean($("policy-audit").querySelector("details")?.open);
    $("policy-audit").innerHTML = auditTop.length
      ? `<details${wasOpen ? " open" : ""}><summary>最近放行 / 拒绝审计</summary><ul>${auditTop.map((a) => `<li>#${esc(a.id)} ${esc(a.ts)} · ${esc(a.actor)}/${esc(a.capability)} · <b>${esc(a.decision)}</b> · ${esc(a.reason_code)} · 剩余 ${esc(a.remaining?.count ?? "—")}<br><span class="muted">${esc(a.reason)} · run=${esc(a.run_id || "—")} task=${esc(a.task_id ?? "—")} <span class="audit-cmd">command=${esc(a.command_id || "—")}</span></span></li>`).join("")}</ul></details>`
      : "暂无策略审计";
  }
  const a = state.automation;
  if (a) {
    if (!state.automationDirty && !automationFormFocused()) {
      $("auto-reconnect").checked = !!a.reconnect_enabled;
      $("auto-notify").checked = !!a.notifications_enabled;
      $("auto-schedule").checked = (a.schedules || []).some((s) => s.enabled);
      $("auto-webhook").value = a.webhook_url || "";
      const s = (a.schedules || [])[0];
      if (s) { $("auto-time").value = s.time_utc || "08:00"; $("auto-task").value = s.task_type || "StartUp"; }
    }
    $("automation-status").textContent = `reconnect=${!!a.reconnect_enabled} notify=${!!a.notifications_enabled} schedules=${(a.schedules || []).filter((s) => s.enabled).length} · ${a.last_result || "未执行"}`;
  }
  $("diagnosis-export-result").textContent = state.diagnosisExport;
  window.MaaDailyUI?.sync?.();
  window.MaaDebugUI?.sync?.();
}

async function grantPolicy(effect) {
  if (!canWrite()) { toast("请先获取 GUI 控制权；AI 不能自行提权", "err"); return; }
  const scope = $("policy-scope").value;
  const current = state.status?.current_run;
  if (scope === "this_run" && !current) { toast("this_run 需要活动 run", "err"); return; }
  const count = Number($("policy-count").value);
  if (!Number.isInteger(count) || count < 1 || count > 100000) {
    toast("次数预算必须是 1 到 100000 之间的整数", "err");
    return;
  }
  let ttlSeconds = null;
  if (scope === "time_window") {
    const ttl = Number($("policy-ttl").value);
    if (!Number.isInteger(ttl) || ttl < 1 || ttl > 604800) {
      toast("时间窗口（秒）必须是 1 到 604800 之间的整数", "err");
      return;
    }
    ttlSeconds = ttl;
  }
  const request = {
    capability: $("policy-capability").value,
    subject: $("policy-subject").value,
    scope,
    effect,
    budget: { count, daily_limit: count, cooldown_ms: 0 },
    conditions: { allowed_task_types: scope === "this_run" && current?.task_type ? [current.task_type] : [] },
    reason: effect === "auto_deny" ? "human remembered denial" : "human remembered approval",
    ttl_seconds: ttlSeconds,
    run_id: scope === "this_run" ? current?.run_id : null,
  };
  await runExclusiveOp("policy", async () => {
    try {
      await rpc("policy.grant", request);
      toast(effect === "auto_deny" ? "已记住拒绝，可立即撤销" : "已按作用域和预算自动放行", "ok");
      await pollCoreNow();
    } catch (e) { toast(`授权失败：${errText(e)}`, "err"); }
  });
}

async function saveAutomation() {
  if (!canWrite()) { toast("请先获取 GUI 控制权", "err"); return; }
  await runExclusiveOp("auto-save", async () => {
    const enabled = $("auto-schedule").checked;
    const prev = state.automation || {};
    const { last_result: _ignoredLastResult, ...prevConfig } = prev;
    const prevSchedules = Array.isArray(prev.schedules) ? prev.schedules : [];
    const firstSchedule = {
      ...(prevSchedules[0] || { id: "default" }),
      enabled,
      time_utc: $("auto-time").value || "08:00",
      task_type: $("auto-task").value,
    };
    const config = {
      ...prevConfig,
      reconnect_enabled: $("auto-reconnect").checked,
      notifications_enabled: $("auto-notify").checked,
      webhook_url: $("auto-webhook").value.trim() || null,
      schedules: [firstSchedule, ...prevSchedules.slice(1)],
    };
    try {
      if (config.notifications_enabled && "Notification" in window && Notification.permission === "default") await Notification.requestPermission();
      const r = await rpc("automation.configure", { config });
      state.automation = { ...r.config, last_result: r.last_result };
      state.automationDirty = false;
      toast("自动化配置已保存；执行仍受 Policy/租约/预算限制", "ok");
      await pollCoreNow();
    } catch (e) {
      $("policy-panel").open = true;
      toast(`保存自动化失败：${errText(e)}。若是 policy_approval_required，请先在策略区批准 config:write`, "err");
    }
  });
}

// ------------------------------------------------------------------ diagnosis
async function diagnose(runId) {
  const ticket = ++state.diagnosisRequest;
  const result = await safeRpc("trace.query", { ...(runId ? { run_id: runId } : {}), limit: 1, tail: true });
  if (ticket !== state.diagnosisRequest) return;
  state.diag = result;
  const run = result?.run_summary;
  if (run && ["completed", "failed"].includes(run.status) && state.automation?.notifications_enabled && !state.notifiedRuns.has(run.run_id)) {
    state.notifiedRuns.add(run.run_id);
    if ("Notification" in window && Notification.permission === "granted") new Notification(`MAA-RS ${run.task_type} ${run.status}`, { body: run.run_id });
  }
  renderDiagnosis();
}

function renderDiagnosis() {
  const el = $("diagnosis");
  const result = state.diag;
  renderFailureSummary(result?.failure);
  const d = result?.diagnostic;
  if (!d) {
    el.innerHTML = `<span class="muted">${result ? "暂无运行诊断" : "诊断读取失败，检查 daemon 连接"}</span>`;
    renderLastAction();
    return;
  }
  const rs = result.run_summary || {};
  const statusCls = rs.status === "completed" ? "ok" : rs.status === "failed" ? "err" : "warn";
  const a = d.last_device_action;
  const cands = d.candidates || [];
  const rejected = cands.filter((c) => !c.matched);
  const tags = [
    `<span class="chip">${esc(rs.task_type || "?")}</span>`,
    chip(rs.status, statusCls),
    `<span class="chip" title="${esc(rs.run_id)}">run ${esc(shortRun(rs.run_id))}</span>`,
    `<span class="chip ok" title="last_successful_node">最后命中 ${esc(d.last_successful_node || "—")}</span>`,
    d.first_failed_node ? `<span class="chip err" title="first_failed_node · seq ${esc(d.failure_seq ?? "?")}">首个失败 ${esc(d.first_failed_node)}</span>` : "",
    d.reason_code ? chip(d.reason_code, "err") : "",
    d.evidence_missing ? `<span class="chip warn" title="evidence_missing=true">证据不完整</span>` : "",
    d.history_truncated ? `<span class="chip warn" title="history_truncated=true：内存环形缓冲已截断，完整记录见 trace.jsonl">历史已截断</span>` : "",
  ].filter(Boolean);
  const lines = [];
  const ev = d.evidence || d.branch_reason;
  if (ev) lines.push(`<div class="diag-line"><span class="k">证据</span><span class="v" title="${esc(ev)}">${esc(ev)}</span></div>`);
  if (a) {
    lines.push(
      `<div class="diag-line"><span class="k">动作</span><span class="v">${esc(d.last_device_node || "?")} · 下发 ${chip(a.dispatch_status)} · 验证 ${chip(a.verification, a.verification === "verified" ? "ok" : a.verification === "failed" ? "err" : "warn")} · 帧 ${esc(a.pre_frame_id || "?")} → ${esc(a.post_frame_id || "?")} · ${esc(fmtNum(a.dispatch_ms))} ms${a.failure_reason ? ` · <span title="${esc(a.failure_reason)}">${esc(a.failure_reason)}</span>` : ""}</span></div>`,
    );
  }
  lines.push(`<div class="diag-line"><span class="k">建议</span><span class="v" title="${esc(d.recovery)}">${esc(RECOVERY_LABELS[d.recovery] || d.recovery)}</span></div>`);
  const candHtml = cands.length
    ? `<details class="diag-cands"><summary>候选 ${cands.length} 项（淘汰 ${rejected.length}）</summary><ol>${cands
        .map(
          (c) =>
            `<li class="${c.matched ? "ok" : ""}"><b>${esc(c.target)}</b> ${c.matched ? chip("matched", "ok") : chip("unmatched")}${
              c.score != null ? ` <span class="muted">score ${esc(fmtNum(c.score, 3))}</span>` : ""
            }${c.reason ? ` <span class="muted" title="${esc(c.reason)}">· ${esc(c.reason)}</span>` : ""}</li>`,
        )
        .join("")}</ol></details>`
    : "";
  el.innerHTML =
    `<div class="diag-tags">${tags.join("")}<span class="spacer"></span>` +
    `<button class="link" data-copy="diag-text">复制原文</button><button class="link" data-copy="diag-json">复制 JSON</button></div>` +
    lines.join("") +
    candHtml;
  renderLastAction();
}

function renderFailureSummary(f) {
  const el = $("failure-summary");
  if (!f || f.category === "none") { el.hidden = true; el.textContent = ""; return; }
  el.hidden = false;
  const categoryLabels = {
    adb_disconnected: "ADB 断开 / 设备不在线", capture_or_resolution: "分辨率 / 截图异常",
    popup_or_unknown_surface: "弹窗 / 未知界面", recognition_mismatch: "模板 / OCR 不匹配",
    permission_or_policy: "权限 / 租约 / Policy 拒绝", action_unknown: "动作 unknown / 验证失败", other: "其他失败",
  };
  el.innerHTML = `<b>失败结论：${esc(categoryLabels[f.category] || f.category)}</b><div>${esc(f.summary || "")}</div>` +
    `<div class="small">最后成功：${esc(f.last_successful_node || "—")} · 首个失败：${esc(f.first_failed_node || "—")} · 动作 ${esc(f.dispatch_status || "—")}/${esc(f.verification || "—")}</div>` +
    `<div class="small">设备：${esc(f.device_state || "—")} · 租约：${esc(f.control_state || "—")} · 策略：${esc(f.policy_state || "—")}</div>` +
    `<div class="small">根因证据：${esc(f.evidence || "—")}</div><div class="small">建议：${esc(f.suggested_action || "—")}</div>`;
}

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

// ------------------------------------------------------------------ settings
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

function renderSettings() {
  const cfg = state.config;
  const r = state.daemon?.resource || {};
  const ocr = r.ocr || {};
  const setKv = (id, text) => {
    $(id).textContent = text;
    $(id).title = text;
  };
  setKv("cfg-variant", cfg?.client_variant || r.client_variant || "—");
  setKv("cfg-resource-root", cfg?.resource_root || r.root || "—");
  setKv(
    "cfg-resource-counts",
    r.node_count != null || r.template_count != null
      ? `${r.node_count ?? "?"} 节点 / ${r.template_count ?? "?"} 模板${r.warnings != null ? ` · ${r.warnings} 警告` : ""}`
      : "—",
  );
  setKv("cfg-ocr", [ocr.rec_version, ocr.det_version].filter(Boolean).join(" / ") || "—");
  setKv("cfg-trace-dir", cfg?.trace?.trace_dir || "—");

  const errs = cfg ? validateForm(readForm()) : [];
  const errBox = $("cfg-errors");
  errBox.hidden = !errs.length;
  errBox.innerHTML = errs.map((e) => `<div>${esc(e)}</div>`).join("");
  const dirty = formDirty();
  $("settings-dirty").hidden = !dirty;

  const msg = $("config-msg");
  if (state.settingsMsg.text) {
    msg.hidden = false;
    msg.textContent = state.settingsMsg.text;
    msg.className = `settings-msg ${state.settingsMsg.kind || ""}`.trim();
  } else {
    msg.hidden = true;
    msg.textContent = "";
    msg.className = "settings-msg";
  }
  const daemonOk = !!state.daemon?.connected;
  $("btn-config-refresh").disabled = !daemonOk || state.busy || state.pendingOps.has("config-refresh");
  $("btn-config-reset").disabled = !dirty || state.busy;
  const save = $("btn-config-save");
  save.disabled = !daemonOk || state.busy || !canWrite() || !dirty || errs.length > 0;
  save.title = !canWrite() ? "需要先获取控制权" : !dirty ? "没有修改" : errs.length ? "请先修正输入错误" : "config.patch 并回读校验";
}

function populateConfigForm(cfg) {
  $("cfg-adb-path").value = cfg?.connection?.adb_path || "";
  $("cfg-address").value = cfg?.connection?.address || "";
  $("cfg-log-level").value = cfg?.log_level || "info";
  $("cfg-keep-frames").value = cfg?.trace?.keep_frames ?? 32;
}

async function loadConfig(populate = true) {
  if (!invoke || state.pollingConfig) return;
  state.pollingConfig = true;
  try {
    const cfg = await rpc("config.get", {});
    state.config = cfg;
    if (populate) populateConfigForm(cfg);
    renderSettings();
  } catch (e) {
    state.settingsMsg = { kind: "err", text: `读取配置失败：${errText(e)}` };
    renderSettings();
  } finally {
    state.pollingConfig = false;
  }
}

async function saveConfig() {
  if (state.busy) return;
  const f = readForm();
  const errs = validateForm(f);
  if (errs.length) {
    state.settingsMsg = { kind: "err", text: `未保存：${errs.join("；")}` };
    renderSettings();
    return;
  }
  const patch = {
    connection: { adb_path: f.adbPath || null, address: f.address, config: state.config?.connection?.config || "" },
    log_level: f.logLevel,
    trace: { keep_frames: Number(f.rawFrames) },
  };
  state.busy = true;
  state.settingsMsg = { kind: "", text: "保存中…" };
  renderCore();
  renderQueue();
  try {
    const updated = await rpc("config.patch", { patch });
    state.config = updated;
    await loadConfig(false);
    const readback = state.config || updated;
    populateConfigForm(readback);
    if (f.adbPath) $("adb-path").value = f.adbPath;
    if (f.address) $("serial").value = f.address;
    saveInputs();
    const conn = readback.connection;
    state.settingsMsg = {
      kind: "ok",
      text:
        `已保存并回读：log_level=${readback.log_level} · keep_frames=${readback.trace?.keep_frames}` +
        ` · connection=${conn ? `${conn.adb_path || "adb"} @ ${conn.address || "—"}` : "null"}`,
    };
    toast("设置已保存", "ok");
  } catch (e) {
    state.settingsMsg = { kind: "err", text: `保存失败（daemon 拒绝，未做任何修改）：${errText(e)}` };
    toast("设置保存失败", "err");
  } finally {
    state.busy = false;
    await pollCoreNow();
    renderCore();
    renderQueue();
  }
}

// ------------------------------------------------------------------ catalog / queue
function renderCatalog() {
  const el = $("catalog-list");
  if (!state.daemon?.connected) {
    el.className = "catalog-list muted";
    el.textContent = "等待 daemon…";
    return;
  }
  if (!state.catalog.length) {
    el.className = "catalog-list muted";
    el.textContent = "catalog 为空";
    return;
  }
  el.className = "catalog-list";
  el.innerHTML = state.catalog
    .map((entry) => {
      const impl = entry.implemented ? `<span class="impl">已实现</span>` : `<span class="unimpl">未实现（不可启动）</span>`;
      const checked = state.selectedTaskTypes.has(entry.type) ? "checked" : "";
      const disabled = entry.implemented ? "" : "disabled";
      return `<label class="catalog-item"><span class="ellipsis" title="${esc(entry.display_name || "")}"><input type="checkbox" class="catalog-check" data-task-type="${esc(entry.type)}" ${checked} ${disabled} /> <b>${esc(entry.type)}</b> <span class="muted small">${esc(entry.display_name || "")}</span></span>${impl}</label>`;
    })
    .join("");
  renderPcTaskConfig();
  window.MaaDailyUI?.sync?.();
}

function isDailyFightStepEnabled() {
  const box = document.querySelector('input.daily-step-check[data-step="generic_fight"]');
  return !!(box && box.checked);
}

function renderPcTaskConfig() {
  const wrap = $("pc-task-config");
  const dailyFs = $("daily-run-config");
  const fightFs = $("generic-fight-config");
  if (!wrap || !dailyFs || !fightFs) return;
  const showDaily = state.selectedTaskTypes.has("DailyRun");
  const showFight = state.selectedTaskTypes.has("GenericFight") || (showDaily && isDailyFightStepEnabled());
  dailyFs.hidden = !showDaily;
  fightFs.hidden = !showFight;
  wrap.hidden = !showDaily && !showFight;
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

async function addSelectedTasks() {
  const selected = state.catalog.filter((e) => e.implemented && state.selectedTaskTypes.has(e.type)).map((e) => e.type);
  if (!selected.length) {
    toast("请先勾选至少一个已实现的任务", "err");
    return;
  }
  await runExclusiveOp("add-selected", async () => {
    for (const type of selected) {
      let params = {};
      try {
        if (type === "StartUp") params = { start_game_enabled: false };
        else if (type === "GenericFight") params = buildGenericFightParams(false);
        else if (type === "DailyRun") params = buildDailyRunParams();
      } catch (e) {
        toast(e.message || String(e), "err");
        break;
      }
      const ok = await action("task.append", { type, params });
      if (!ok) break;
    }
  });
}

async function enqueueRecommendedDaily() {
  await runExclusiveOp("enqueue-daily-recommended", async () => {
    if (!canWrite()) {
      toast("请先获取 GUI 控制权后再排入队列", "err");
      return;
    }
    const st = state.status?.state || "unknown";
    const editable = !["connecting", "running", "paused"].includes(st);
    if (!editable) {
      toast("当前运行状态不允许修改队列", "err");
      return;
    }
    const missing = RECOMMENDED_DAILY_QUEUE.filter(
      (type) => !state.catalog.some((e) => e.type === type && e.implemented === true),
    );
    if (missing.length) {
      toast(`无法排入日常推荐队列：以下任务缺失或未实现：${missing.join("、")}`, "err");
      return;
    }
    let added = 0;
    for (const type of RECOMMENDED_DAILY_QUEUE) {
      const ok = await action("task.append", { type, params: {} });
      if (!ok) break;
      added += 1;
    }
    toast(
      `已排入 ${added}/${RECOMMENDED_DAILY_QUEUE.length} 项日常推荐任务（仅入队，未自动开始/授权）`,
      added === RECOMMENDED_DAILY_QUEUE.length ? "ok" : "err",
    );
  });
}

async function removeAllPending() {
  await runExclusiveOp("remove-pending", async () => {
    const pending = state.tasks.filter((t) => t.state === "pending");
    let removed = 0;
    for (const t of pending) {
      const ok = await action("task.remove", { task_id: t.task_id });
      if (!ok) break;
      removed++;
    }
    toast(`已移除 ${removed}/${pending.length} 个待执行任务`, removed === pending.length ? "ok" : "err");
  });
}

function renderQueue() {
  const list = $("task-queue");
  const pending = state.tasks.filter((t) => t.state === "pending");
  const history = state.tasks.filter((t) => t.state !== "pending" && !state.hiddenTaskIds.has(t.task_id));
  $("qf-pending").textContent = pending.length ? `(${pending.length})` : "";
  $("qf-history").textContent = history.length ? `(${history.length})` : "";
  $("queue-count").textContent = pending.length ? `${pending.length} 待执行` : "";
  document.querySelectorAll("#queue-filter .seg-btn").forEach((b) => b.classList.toggle("active", b.dataset.qf === state.queueFilter));
  const shown = state.queueFilter === "pending" ? pending : state.queueFilter === "history" ? history : [...pending, ...history].sort((a, b) => a.task_id - b.task_id);
  $("btn-hide-finished").disabled = !history.length;
  if (!shown.length) {
    const msg =
      state.queueFilter === "pending"
        ? "没有待执行任务（勾选任务后点「添加所选任务」）"
        : state.queueFilter === "history"
          ? "没有已结束的任务"
          : "队列为空";
    list.innerHTML = `<li class="queue-empty">${msg}</li>`;
    updateButtons();
    window.MaaDailyUI?.sync?.();
    return;
  }
  const canEdit = canWrite() && !["connecting", "running", "paused"].includes(state.status?.state || "unknown") && !state.busy;
  const curRun = state.status?.current_run;
  list.innerHTML = shown
    .map((t) => {
      const params = t.params ? JSON.stringify(t.params) : "{}";
      const remove = t.state === "pending" ? `<button data-remove="${esc(t.task_id)}" ${canEdit ? "" : "disabled"}>移除</button>` : "";
      const live = curRun && curRun.task_id === t.task_id ? " live" : "";
      return `<li class="queue-item state-${esc(t.state)}${live}">
        <div class="main">
          <div><b>#${esc(t.task_id)} ${esc(t.task_type)}</b> <span class="chip small" title="${esc(t.state)}">${esc(label(t.state))}</span></div>
          <div class="meta ellipsis" title="${esc(params)}">${esc(params)}</div>
        </div>${remove}
      </li>`;
    })
    .join("");
  updateButtons();
}

// ------------------------------------------------------------------ trace view
function knownRuns() {
  // Merge daemon-side trace.runs (if available) with run ids seen in this session.
  const map = new Map();
  for (const r of state.runs) map.set(r.run_id, r);
  for (const t of state.traces) if (!map.has(t.run_id)) map.set(t.run_id, { run_id: t.run_id, task_type: t.task_type, task_id: t.task_id, status: "?" });
  return [...map.values()];
}

function currentRunId() {
  return state.status?.current_run?.run_id || state.followRunId || state.runs[0]?.run_id || state.traces[state.traces.length - 1]?.run_id || null;
}

function viewRunId() {
  if (state.traceView === "all") return null;
  if (state.traceView === "current") return currentRunId();
  return state.traceView;
}

function renderTraceViewSelect() {
  const sel = $("trace-view");
  const runs = knownRuns();
  const keep = state.traceView;
  const cur = currentRunId();
  sel.innerHTML =
    `<option value="current">当前 run${cur ? ` (${esc(shortRun(cur))})` : ""}</option><option value="all">本会话全部</option>` +
    runs
      .map((r) => `<option value="${esc(r.run_id)}">#${esc(r.task_id ?? "?")} ${esc(r.task_type || "")} · ${esc(label(r.status))} · ${esc(shortRun(r.run_id))}</option>`)
      .join("");
  sel.value = [...sel.options].some((o) => o.value === keep) ? keep : "current";
}

function findTraceBySeq(seq) {
  if (seq == null) return null;
  return (
    state.traces.find((t) => t.seq === seq) ||
    state.historyTraces.items.find((t) => t.seq === seq) ||
    null
  );
}

function selectTraceBySeq(seq) {
  state.selectedTraceSeq = seq;
  const t = findTraceBySeq(seq);
  if (t?.run_id) void diagnose(t.run_id);
  renderTraces();
}

function renderTraceDetail() {
  const el = $("trace-detail");
  const trace = findTraceBySeq(state.selectedTraceSeq);
  el.textContent = trace ? JSON.stringify(trace, null, 2) : "点击上方任意一行查看完整 trace";
  const previewBtn = $("btn-preview-trace-frame");
  if (previewBtn) {
    previewBtn.disabled = !trace?.frame_id;
  }
  window.MaaDebugUI?.sync?.();
}

function visibleTraces() {
  const rid = viewRunId();
  if (state.traceView !== "current" && state.traceView !== "all" && rid) {
    const bySeq = new Map();
    for (const t of state.traces) if (t.run_id === rid) bySeq.set(t.seq, t);
    if (state.historyTraces.runId === rid) {
      for (const t of state.historyTraces.items) bySeq.set(t.seq, t);
    }
    return [...bySeq.values()].sort((a, b) => a.seq - b.seq);
  }
  return state.traces.filter((t) => t.seq > state.traceClearedSeq && (!rid || t.run_id === rid));
}

function renderTraces() {
  const wrap = $("trace-wrap");
  const tbody = $("trace-body");
  const nearBottom = wrap.scrollHeight - wrap.scrollTop - wrap.clientHeight < 48;
  const prevScroll = wrap.scrollTop;
  const rows = visibleTraces();
  const live = state.status?.current_run?.run_id;
  $("trace-count").textContent = `${rows.length} / ${state.traces.length} 条`;
  if (!rows.length) {
    tbody.innerHTML = `<tr class="empty-row"><td colspan="9">${state.traces.length ? "当前视图没有 trace（换个视图或 run）" : "暂无 NodeTrace（运行任务后显示）"}</td></tr>`;
  } else {
    tbody.innerHTML = rows
      .map((t) => {
        const d = t.decision || {};
        const a = t.action;
        const s = t.stages;
        const obs = t.observation || {};
        const outcome = d.outcome || "—";
        const actionText = a ? `${ACTION_LABELS[a.kind] || a.kind}${a.ok ? " ✓" : " ✗"}` : "—";
        const cls = [];
        if (t.seq === state.selectedTraceSeq) cls.push("selected");
        if (live && t.run_id === live) cls.push("live-run");
        if (outcome === "error" || (a && a.ok === false)) cls.push("error");
        else if (outcome === "matched") cls.push("matched");
        else if (outcome === "unmatched") cls.push("unmatched");
        const elapsed = fmtNum(obs.elapsed_ms);
        const ver = s?.verification;
        const hasFrame = !!t.frame_id;
        return `<tr data-seq="${esc(t.seq)}" class="${cls.join(" ")}">
          <td>${esc(t.seq)}</td>
          <td title="${esc(t.run_id)}">${esc(shortRun(t.run_id))}</td>
          <td title="${esc(t.node)}">${esc(t.node)}</td>
          <td>${esc(t.attempt ?? "")}</td>
          <td title="${esc(outcome)}">${esc(label(outcome))}</td>
          <td title="${esc(d.reason_code)}${d.reason ? " · " + esc(d.reason) : ""}">${esc(LABELS[d.reason_code] || d.reason_code || "")}</td>
          <td title="${esc(a ? `${a.kind} ok=${a.ok}${a.error ? " " + a.error : ""}` : "")}">${esc(actionText)}</td>
          <td title="${esc(ver || "")}" class="ver-${esc(ver || "none")}">${ver ? esc(label(ver)) : ""}</td>
          <td class="dbg-td-time"><span class="dbg-time-val">${elapsed ? `${esc(elapsed)} ms` : ""}</span><span class="dbg-row-actions"><button type="button" class="dbg-row-act" data-row-act="preview" data-seq="${esc(t.seq)}" ${hasFrame ? "" : "disabled"} title="${hasFrame ? "只读预览此帧" : "此 trace 无关联帧"}">预览此帧</button><button type="button" class="dbg-row-act" data-row-act="copy" data-seq="${esc(t.seq)}" title="复制完整 NodeTrace JSON">复制</button></span></td>
        </tr>`;
      })
      .join("");
  }
  if (nearBottom) wrap.scrollTop = wrap.scrollHeight;
  else wrap.scrollTop = prevScroll;
  renderTraceDetail();
}

function onNewRun(runId) {
  if (!runId) return;
  state.followRunId = runId;
  if (!state.traceLocked && state.traceView !== "all" && state.traceView !== "current") state.traceView = "current";
  renderTraceViewSelect();
  renderTraces();
}

// ------------------------------------------------------------------ events / logs
function summarizeEvent(ev) {
  const d = ev.data || {};
  switch (ev.kind) {
    case "state.changed":
      return `state=${d.state ?? "?"}${d.previous ? ` (previous=${d.previous})` : ""}`;
    case "connection.changed":
      return `state=${d.state ?? "?"} connected=${d.connected ?? "?"}${d.address ? ` addr=${d.address}` : ""}`;
    case "run.started":
      return `run_id=${d.run_id ?? ev.run_id ?? "?"} task_type=${d.task_type ?? ""}`;
    case "run.finished": {
      let s = `status=${d.status ?? "?"} steps=${d.steps ?? "?"} trace_count=${d.trace_count ?? "?"}`;
      if (d.failed_node) s += ` failed_node=${d.failed_node}`;
      if (d.failed_reason_code) s += ` failed_reason_code=${d.failed_reason_code}`;
      if (d.error?.message) s += ` error=${d.error.message}`;
      return s;
    }
    case "node.trace":
      return (
        `node=${d.node ?? "?"} attempt=${d.attempt ?? "?"} ${d.decision?.outcome ?? "?"}/${d.decision?.reason_code ?? "?"}` +
        (d.action ? ` action=${d.action.kind} ok=${d.action.ok}` : "")
      );
    case "task.started":
      return `task_id=${d.task_id ?? ev.task_id ?? "?"} run_id=${d.run_id ?? ev.run_id ?? "?"}`;
    case "task.paused":
    case "task.resumed":
      return `run_id=${d.run_id ?? "?"} node=${d.node ?? "?"}`;
    case "task.finished":
      return `task_id=${d.task_id ?? ev.task_id ?? "?"} run_id=${d.run_id ?? ev.run_id ?? "?"} status=${d.status ?? "?"}`;
    default:
      return JSON.stringify(d).slice(0, 180);
  }
}

function matchQuery(...parts) {
  const q = state.logQuery.toLowerCase();
  return !q || parts.some((p) => String(p ?? "").toLowerCase().includes(q));
}

function followScroll(el, render) {
  const nearBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 36;
  const prev = el.scrollTop;
  render();
  if (nearBottom && !state.logPaused) el.scrollTop = el.scrollHeight;
  else el.scrollTop = prev;
}

function visibleEvents() {
  return state.events.filter((ev) => matchQuery(ev.kind, summarizeEvent(ev)));
}

function renderEvents() {
  const el = $("events-view");
  const rows = visibleEvents();
  $("event-count").textContent = state.events.length ? `(${rows.length}${rows.length !== state.events.length ? "/" + state.events.length : ""})` : "";
  followScroll(el, () => {
    el.innerHTML = rows.length
      ? rows.map((ev) => `<div class="stream-line"><span class="ts">${esc(fmtTime(ev.ts))}</span> <span class="kind">#${esc(ev.seq)} ${esc(ev.kind)}</span> ${esc(summarizeEvent(ev))}</div>`).join("")
      : `<div class="stream-empty">${state.events.length ? "没有匹配的事件" : "等待结构化事件（state.changed / run.finished / node.trace …）"}</div>`;
  });
  window.MaaDebugUI?.sync?.();
}

function visibleLogs() {
  const min = LEVEL_RANK[state.logLevel] ?? 2;
  return state.logs.filter(
    (r) => r.seq > state.logsClearedSeq && (LEVEL_RANK[String(r.level || "info").toLowerCase()] ?? 2) >= min && matchQuery(r.target, r.message),
  );
}

function renderLogs() {
  const el = $("logs-view");
  const rows = visibleLogs();
  $("log-count").textContent = state.logs.length ? `(${rows.length}${rows.length !== state.logs.length ? "/" + state.logs.length : ""})` : "";
  followScroll(el, () => {
    el.innerHTML = rows.length
      ? rows
          .map((rec) => {
            const lvl = String(rec.level || "info").toLowerCase();
            return `<div class="stream-line level-${esc(lvl)}"><span class="ts">${esc(fmtTime(rec.ts))}</span> #${esc(rec.seq)} [${esc(lvl)}] ${esc(rec.target)} ${esc(rec.message)}</div>`;
          })
          .join("")
      : `<div class="stream-empty">${state.logs.length ? "没有匹配的日志（调整搜索或级别）" : "暂无可显示日志"}</div>`;
  });
  window.MaaDebugUI?.sync?.();
}

function trimLogs() {
  state.logs.sort((a, b) => a.seq - b.seq);
  if (state.logs.length > state.logKeep) {
    const drop = state.logs.splice(0, state.logs.length - state.logKeep);
    for (const r of drop) state.seenLogs.delete(r.seq);
  }
}

// ------------------------------------------------------------------ rpc
function newCommandId() {
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, "0")).join("");
}
async function rpc(method, params = {}) {
  if (!invoke) throw new Error("不在 Tauri 运行时中");
  return await invoke("rpc_call_proxy", { method, params, commandId: newCommandId() });
}
async function safeRpc(method, params = {}) {
  if (!invoke) return null;
  try {
    return await rpc(method, params);
  } catch (e) {
    console.warn(`rpc ${method} failed`, e);
    return null;
  }
}

async function action(method, params = {}, after) {
  if (state.busy) return false;
  state.busy = true;
  state.pageError = "";
  renderCore();
  renderQueue();
  let ok = true;
  try {
    if (
      invoke &&
      state.daemon?.connected &&
      !canWrite() &&
      !state.authority?.owner &&
      method !== "control.release"
    ) {
      state.epoch = await invoke("take_control", { expectedEpoch: null });
      state.authority = await safeRpc("control.status");
    }
    const result = await rpc(method, params);
    if (after) await after(result);
  } catch (e) {
    ok = false;
    state.pageError = `${method} 失败：${errText(e)}`;
    toast(state.pageError, "err");
  } finally {
    state.busy = false;
    await pollCoreNow();
    renderCore();
    renderQueue();
  }
  return ok;
}

async function capture() {
  if (state.busy) return;
  const writer = canWrite();
  const method = writer ? "core.screenshot" : "observe.screenshot";
  const out = $("capture-result");
  out.className = "capture-result small";
  out.textContent = writer ? "截图中…" : "只读截图中…";
  state.busy = true;
  updateButtons();
  try {
    const frame = await rpc(method, {});
    out.className = "capture-result small ok";
    out.textContent = `✓ ${frame.frame_id} · ${frame.width}×${frame.height}`;
    out.title = `${method}\n${frame.path || ""}`;
    toast(`新帧 ${frame.frame_id}（${writer ? "core.screenshot" : "只读 observe.screenshot"}）`, "ok");
    window.MaaDailyUI?.onFrameCaptured?.(frame, method);
    return frame;
  } catch (e) {
    out.className = "capture-result small err";
    out.textContent = `✗ ${errText(e)}`;
    out.title = String(e);
    return null;
  } finally {
    state.busy = false;
    await pollCoreNow();
  }
}

// ------------------------------------------------------------------ ingest
function ingestTraces(list) {
  let changed = false;
  for (const t of list) {
    if (!t || t.seq == null || state.seenTraces.has(t.seq)) continue;
    state.seenTraces.add(t.seq);
    state.traces.push(t);
    changed = true;
  }
  if (!changed) return;
  state.traces.sort((a, b) => a.seq - b.seq);
  if (state.traces.length > MAX_TRACES) {
    const drop = state.traces.splice(0, state.traces.length - MAX_TRACES);
    for (const t of drop) state.seenTraces.delete(t.seq);
  }
  renderTraces();
}

function addLog(rec) {
  if (!rec || rec.seq == null || state.seenLogs.has(rec.seq)) return false;
  state.seenLogs.add(rec.seq);
  state.maxLogSeq = Math.max(state.maxLogSeq, rec.seq);
  state.logs.push(rec);
  return true;
}

function mergeLogs(list) {
  let changed = false;
  for (const rec of list) changed = addLog(rec) || changed;
  if (!changed) return;
  trimLogs();
  renderLogs();
}

async function refreshRuns() {
  const runs = await safeRpc("trace.runs", { limit: 30 });
  if (Array.isArray(runs)) state.runs = runs; // older daemons: method missing -> keep session-derived list
  renderTraceViewSelect();
}

function handleEvent(ev) {
  if (!ev || ev.seq == null) return;
  const key = `${ev.kind}:${ev.seq}`;
  if (state.seenEvents.has(key)) return;
  state.seenEvents.add(key);
  state.events.push(ev);
  if (state.events.length > MAX_EVENTS) {
    const drop = state.events.splice(0, state.events.length - MAX_EVENTS);
    for (const e of drop) state.seenEvents.delete(`${e.kind}:${e.seq}`);
  }
  state.lastEvent = ev;
  renderEvents();
  if (ev.kind === "node.trace" && ev.data && ev.data.seq != null) ingestTraces([ev.data]);
  if (ev.kind === "run.started" || ev.kind === "task.started") onNewRun(ev.data?.run_id || ev.run_id);
  renderCore();
  if (["state.changed", "connection.changed", "run.finished", "task.started", "task.finished", "task.paused", "task.resumed"].includes(ev.kind)) {
    scheduleCorePoll();
  }
  if (ev.kind === "run.finished") {
    const rid = ev.run_id || ev.data?.run_id;
    void refreshRuns();
    if (!state.traceLocked) void diagnose(rid);
    setTimeout(async () => {
      const q = await safeRpc("trace.query", { ...(rid ? { run_id: rid } : {}), limit: 300, tail: true });
      if (Array.isArray(q?.traces)) ingestTraces(q.traces);
    }, 350);
  }
}

function scheduleCorePoll() {
  if (state.corePollScheduled) return;
  state.corePollScheduled = true;
  setTimeout(async () => {
    state.corePollScheduled = false;
    await pollCoreNow();
  }, 120);
}

function resetCoreData() {
  Object.assign(state, {
    status: null,
    tasks: [],
    runs: [],
    traces: [],
    historyTraces: { runId: null, items: [] },
    traceQueryRequest: 0,
    surfaceHint: "",
    logs: [],
    events: [],
    maxLogSeq: 0,
    seenLogs: new Set(),
    seenTraces: new Set(),
    seenEvents: new Set(),
    selectedTraceSeq: null,
    followRunId: null,
    traceClearedSeq: 0,
    logsClearedSeq: 0,
    hiddenTaskIds: new Set(),
    lastEvent: null,
    config: null,
    diag: null,
    settingsMsg: { kind: "", text: "" },
    automationDirty: false,
    lastPolicyAuditSig: null,
  });
  renderTraceViewSelect();
  renderTraces();
  renderLogs();
  renderEvents();
  renderQueue();
  renderCore();
  renderSettings();
}

async function loadCoreAll() {
  const [st, tasks, catalog, logs, traces] = await Promise.all([
    safeRpc("core.status", {}),
    safeRpc("task.list", {}),
    safeRpc("task.catalog", {}),
    safeRpc("log.query", { limit: 1000 }),
    safeRpc("trace.last", { limit: 300 }),
  ]);
  if (st) state.status = st;
  if (Array.isArray(tasks)) state.tasks = tasks;
  if (Array.isArray(catalog)) state.catalog = catalog;
  if (Array.isArray(logs)) mergeLogs(logs);
  if (Array.isArray(traces)) ingestTraces(traces);
  await refreshRuns();
  renderCatalog();
  renderQueue();
  renderCore();
  renderTraces();
  renderLogs();
  renderEvents();
}

async function pollDaemon(force = false) {
  if (!invoke || state.pollingDaemon) return;
  state.pollingDaemon = true;
  try {
    const d = await invoke("daemon_status");
    const changed = d.started_at !== state.daemon?.started_at || d.pid !== state.daemon?.pid;
    state.daemon = d;
    if (changed || !d.connected) {
      state.authority = null;
      state.epoch = null;
      state.diagnosisRequest++;
      state.diag = null;
      $("diagnosis").textContent = d.connected ? "正在读取诊断…" : "等待 daemon 重连";
    }
    renderTop();
    if (d.connected) {
      if (changed) resetCoreData();
      const firstAttach = state.lastPid === null;
      state.lastPid = d.pid ?? null;
      if (force || firstAttach || changed) {
        state.authority = await safeRpc("control.status");
        void diagnose();
        await loadCoreAll();
        await loadConfig(true);
      } else if (!state.config) {
        await loadConfig(true);
      }
      renderStreamPill();
    } else {
      state.status = null;
      renderCatalog();
      renderCore();
      if (!state.autoStartAttempted && !state.startingDaemon) {
        state.autoStartAttempted = true;
        void startDaemon(true);
      }
    }
  } catch (e) {
    state.daemon = { phase: "unreachable", connected: false, last_error: String(e) };
    state.status = null;
    renderTop();
    renderCore();
  } finally {
    state.pollingDaemon = false;
  }
}

async function pollCoreNow() {
  if (!invoke || state.pollingCore) return;
  if (!state.daemon?.connected) {
    renderCore();
    return;
  }
  state.pollingCore = true;
  try {
    state.authority = await safeRpc("control.status");
    const prevRun = state.status?.current_run?.run_id || null;
    const st = await safeRpc("core.status", {});
    if (st) {
      state.status = st;
      if (st.automation?.config) state.automation = { ...st.automation.config, last_result: st.automation.last_result };
    }
    const tasks = await safeRpc("task.list", {});
    if (Array.isArray(tasks)) state.tasks = tasks;
    const logs = await safeRpc("log.query", { since_seq: state.maxLogSeq, limit: 200 });
    if (Array.isArray(logs) && logs.length) mergeLogs(logs);
    const runNow = st?.current_run?.run_id || null;
    if (prevRun !== runNow) {
      if (runNow) onNewRun(runNow);
      if (!state.traceLocked) void diagnose(runNow || prevRun);
      const traces = await safeRpc("trace.last", { limit: 300 });
      if (Array.isArray(traces)) ingestTraces(traces);
    }
    renderCore();
    renderQueue();
  } finally {
    state.pollingCore = false;
  }
}

async function pollStream() {
  if (!invoke || state.pollingStream) return;
  state.pollingStream = true;
  try {
    const d = await invoke("stream_drain");
    if (d) {
      const changed = d.connected !== state.stream.connected || (d.last_error || null) !== (state.stream.last_error || null);
      state.stream = { connected: !!d.connected, last_error: d.last_error || null };
      let logsChanged = false;
      if (Array.isArray(d.items)) {
        for (const frame of d.items) {
          if (frame.method === "event") handleEvent(frame.params);
          else if (frame.method === "log") logsChanged = addLog(frame.params) || logsChanged;
        }
      }
      if (logsChanged) {
        trimLogs();
        renderLogs();
      }
      if (changed) renderStreamPill();
    }
  } catch (e) {
    state.stream = { connected: false, last_error: String(e) };
    renderStreamPill();
  } finally {
    state.pollingStream = false;
  }
}

// ------------------------------------------------------------------ inputs / bindings
function syncProviderFields() {
  const provider = $("conn-provider")?.value || "adb";
  const isPc = provider === "pc_window";
  if ($("adb-fields")) $("adb-fields").hidden = isPc;
  if ($("pc-window-fields")) $("pc-window-fields").hidden = !isPc;
}

const UI_TX_STAGGER_MS = 370;
let uiTxTimer = 0;
let uiTxGen = 0;
let uiGaugeTimer = 0;

// Procedural WebAudio tactile micro-SFX (zero external audio files, lazy init).
const MaaSfx = (() => {
  let ctx = null;
  let enabled = true;
  try {
    const saved = localStorage.getItem("maa.uiSfx");
    if (saved === "0" || saved === "false") enabled = false;
  } catch (_) {
    // ignore storage failure
  }

  function isMuted() {
    if (!enabled || document.hidden) return true;
    return prefersReducedMotion();
  }

  function ensureCtx() {
    if (isMuted()) return null;
    try {
      const AC = window.AudioContext || window.webkitAudioContext;
      if (!AC) return null;
      if (!ctx) ctx = new AC();
      if (ctx.state === "suspended") ctx.resume().catch(() => {});
      return ctx;
    } catch (_) {
      return null;
    }
  }

  function playTone(c, opts) {
    try {
      const t0 = c.currentTime + (opts.delay || 0);
      const dur = opts.dur || 0.03;
      const osc = c.createOscillator();
      const gain = c.createGain();
      osc.type = opts.type || "triangle";
      osc.frequency.setValueAtTime(opts.freqStart, t0);
      if (opts.freqEnd && opts.freqEnd !== opts.freqStart) {
        osc.frequency.exponentialRampToValueAtTime(opts.freqEnd, t0 + dur);
      }
      gain.gain.setValueAtTime(0.0001, t0);
      gain.gain.linearRampToValueAtTime(opts.gain || 0.03, t0 + 0.003);
      gain.gain.exponentialRampToValueAtTime(0.0001, t0 + dur);
      osc.connect(gain);
      gain.connect(c.destination);
      osc.start(t0);
      osc.stop(t0 + dur + 0.005);
    } catch (_) {
      // ignore audio graph errors
    }
  }

  function playNoiseClick(c, delay, dur, freq, peakGain) {
    try {
      const t0 = c.currentTime + (delay || 0);
      const len = Math.max(1, Math.floor(c.sampleRate * dur));
      const buf = c.createBuffer(1, len, c.sampleRate);
      const ch = buf.getChannelData(0);
      for (let i = 0; i < len; i++) ch[i] = (Math.random() * 2 - 1) * (1 - i / len);
      const src = c.createBufferSource();
      src.buffer = buf;
      const bp = c.createBiquadFilter();
      bp.type = "bandpass";
      bp.frequency.setValueAtTime(freq, t0);
      bp.Q.setValueAtTime(2.2, t0);
      const gain = c.createGain();
      gain.gain.setValueAtTime(peakGain, t0);
      gain.gain.exponentialRampToValueAtTime(0.0001, t0 + dur);
      src.connect(bp);
      bp.connect(gain);
      gain.connect(c.destination);
      src.start(t0);
    } catch (_) {
      // ignore audio graph errors
    }
  }

  return {
    isEnabled() { return enabled; },
    setEnabled(next) {
      enabled = !!next;
      try {
        localStorage.setItem("maa.uiSfx", enabled ? "1" : "0");
      } catch (_) {
        // ignore storage failure
      }
      const btn = $("btn-sfx-toggle");
      if (btn) btn.setAttribute("aria-pressed", enabled ? "true" : "false");
    },
    playSwitch() {
      const c = ensureCtx();
      if (!c) return;
      playNoiseClick(c, 0, 0.018, 2200, 0.055);
      playTone(c, { type: "triangle", freqStart: 720, freqEnd: 480, dur: 0.022, gain: 0.045 });
    },
    playBayChoreography() {
      const c = ensureCtx();
      if (!c) return;
      const beats = [
        [0.12, 175, 95],
        [0.175, 210, 115],
        [0.23, 250, 140],
      ];
      for (const [delay, f0, f1] of beats) {
        playTone(c, { type: "triangle", delay, freqStart: f0, freqEnd: f1, dur: 0.028, gain: 0.032 });
        playTone(c, { type: "square", delay, freqStart: 1800, freqEnd: 1800, dur: 0.008, gain: 0.014 });
      }
    },
    playArm() {
      const c = ensureCtx();
      if (!c) return;
      playTone(c, { type: "triangle", delay: 0, freqStart: 640, freqEnd: 640, dur: 0.035, gain: 0.035 });
      playTone(c, { type: "triangle", delay: 0.055, freqStart: 960, freqEnd: 960, dur: 0.035, gain: 0.035 });
    },
    playHandshake() {
      const c = ensureCtx();
      if (!c) return;
      playTone(c, { type: "sine", delay: 0, freqStart: 880, freqEnd: 880, dur: 0.15, gain: 0.032 });
      playTone(c, { type: "sine", delay: 0.07, freqStart: 1318.5, freqEnd: 1318.5, dur: 0.15, gain: 0.032 });
    },
  };
})();
window.MaaSfx = MaaSfx;

function prefersReducedMotion() {
  try {
    return !!window.matchMedia?.("(prefers-reduced-motion: reduce)")?.matches;
  } catch (_) {
    return false;
  }
}

function updateTopbarChannelGauge(targetMode, animate) {
  const sw = $("ui-mode-switch");
  if (sw) sw.dataset.active = targetMode;
  const badge = $("topbar-ch-badge");
  const num = $("topbar-ch-num");
  if (!num) return;
  num.textContent = targetMode === "daily" ? "CH-01" : "CH-02";
  if (uiGaugeTimer) {
    clearTimeout(uiGaugeTimer);
    uiGaugeTimer = 0;
  }
  num.classList.remove("is-up", "is-down");
  badge?.classList.remove("is-tick");
  if (!animate || prefersReducedMotion()) return;
  void num.offsetWidth;
  num.classList.add(targetMode === "debug" ? "is-up" : "is-down");
  badge?.classList.add("is-tick");
  uiGaugeTimer = setTimeout(() => {
    uiGaugeTimer = 0;
    num.classList.remove("is-up", "is-down");
    badge?.classList.remove("is-tick");
  }, 140);
}

function cleanupUiTransition(stage, dailyHome, debugWorkspace) {
  if (uiTxTimer) {
    clearTimeout(uiTxTimer);
    uiTxTimer = 0;
  }
  if (stage) {
    stage.classList.remove("is-tx-active", "is-tx-stagger");
  }
  if (dailyHome) dailyHome.classList.remove("is-tx-in", "is-tx-out");
  if (debugWorkspace) debugWorkspace.classList.remove("is-tx-in", "is-tx-out");
}

function applyUiMode(mode, opts = {}) {
  const normalized =
    mode === "debug" || mode === "pro"
      ? "debug"
      : "daily";
  const isDaily = normalized === "daily";
  const prevMode = document.body.dataset.uiMode || "";
  const stage = $("prts-stage");
  const dailyHome = $("daily-home");
  const debugWorkspace = $("debug-workspace");
  const immediate =
    !!opts.immediate ||
    !prevMode ||
    prevMode === normalized ||
    !stage ||
    !dailyHome ||
    !debugWorkspace ||
    prefersReducedMotion();

  document.body.dataset.uiMode = normalized;
  document.body.classList.remove("simple-mode");
  const btnDaily = $("btn-mode-daily");
  const btnDebug = $("btn-mode-debug");
  if (btnDaily) {
    btnDaily.classList.toggle("active", isDaily);
    btnDaily.setAttribute("aria-pressed", isDaily ? "true" : "false");
  }
  if (btnDebug) {
    btnDebug.classList.toggle("active", !isDaily);
    btnDebug.setAttribute("aria-pressed", !isDaily ? "true" : "false");
  }
  updateTopbarChannelGauge(normalized, !immediate);
  try {
    localStorage.setItem("maa.uiMode", normalized);
  } catch (_) {
    // ignore storage failure
  }

  uiTxGen += 1;
  cleanupUiTransition(stage, dailyHome, debugWorkspace);

  if (immediate) {
    if (dailyHome) dailyHome.hidden = !isDaily;
    if (debugWorkspace) debugWorkspace.hidden = isDaily;
    window.MaaDailyUI?.syncBgOrbitPhase?.(isDaily ? "daily" : "debug");
    window.MaaDailyUI?.sync?.();
    window.MaaDebugUI?.sync?.();
    window.MaaDailyUI?.applyPerspectiveTransforms?.(false);
    window.MaaDebugUI?.applyDepthTransforms?.(false);
    return;
  }

  const outEl = isDaily ? debugWorkspace : dailyHome;
  const inEl = isDaily ? dailyHome : debugWorkspace;
  const outSnap = isDaily
    ? window.MaaDebugUI?.getDepthState?.()
    : window.MaaDailyUI?.getDepthState?.();

  dailyHome.hidden = false;
  debugWorkspace.hidden = false;
  if (isDaily) window.MaaDailyUI?.seedDepthState?.(outSnap);
  else window.MaaDebugUI?.seedDepthState?.(outSnap);
  window.MaaDailyUI?.syncBgOrbitPhase?.(isDaily ? "daily" : "debug");
  window.MaaDailyUI?.sync?.();
  window.MaaDebugUI?.sync?.();

  outEl.classList.add("is-tx-out");
  inEl.classList.add("is-tx-in");
  void stage.offsetWidth;
  stage.classList.add("is-tx-active", "is-tx-stagger");
  window.MaaSfx?.playSwitch?.();
  window.MaaSfx?.playBayChoreography?.();

  const gen = uiTxGen;
  uiTxTimer = setTimeout(() => {
    if (gen !== uiTxGen) return;
    uiTxTimer = 0;
    outEl.hidden = true;
    cleanupUiTransition(stage, dailyHome, debugWorkspace);
    window.MaaDailyUI?.applyPerspectiveTransforms?.(false);
    window.MaaDebugUI?.applyDepthTransforms?.(false);
  }, UI_TX_STAGGER_MS + 20);
}

function selectTaskPreset(types, dailyConservative) {
  const implemented = new Set(state.catalog.filter((e) => e.implemented).map((e) => e.type));
  state.selectedTaskTypes.clear();
  let matched = 0;
  for (const t of types) {
    if (implemented.has(t)) {
      state.selectedTaskTypes.add(t);
      matched += 1;
    }
  }
  if (dailyConservative) {
    const safeSteps = new Set(["start_up", "infrast_collect", "infrast_shift", "award"]);
    for (const box of document.querySelectorAll("input.daily-step-check")) {
      box.checked = safeSteps.has(box.dataset.step);
    }
  }
  renderCatalog();
  if (matched === 0) {
    toast("当前 daemon 尚未返回匹配任务，请先等待连接或刷新", "warn");
    return false;
  }
  return true;
}

function saveInputs() {
  try {
    localStorage.setItem("maa.connProvider", $("conn-provider")?.value || "adb");
    localStorage.setItem("maa.adbPath", $("adb-path").value.trim());
    localStorage.setItem("maa.serial", $("serial").value.trim());
    localStorage.setItem("maa.touchMode", $("touch-mode").value);
    localStorage.setItem("maa.pcWindowTarget", $("pc-window-target")?.value.trim() || "");
    localStorage.setItem("maa.pcInputMode", $("pc-input-mode")?.value || "auto");
    localStorage.setItem("maa.logKeep", String(state.logKeep));
    localStorage.setItem("maa.logLevel", state.logLevel);
  } catch (_) {
    // ignore storage failure
  }
}

function initInputs() {
  const get = (k, d) => {
    try {
      return localStorage.getItem(k) || d;
    } catch (_) {
      return d;
    }
  };
  if ($("btn-sfx-toggle")) {
    $("btn-sfx-toggle").setAttribute("aria-pressed", MaaSfx.isEnabled() ? "true" : "false");
  }
  applyUiMode(get("maa.uiMode", "daily"), { immediate: true });
  if ($("conn-provider")) $("conn-provider").value = get("maa.connProvider", "adb");
  $("adb-path").value = get("maa.adbPath", "D:\\MuMuPlayer\\nx_main\\adb.exe");
  $("serial").value = get("maa.serial", "127.0.0.1:16384");
  $("touch-mode").value = get("maa.touchMode", "auto");
  if ($("pc-window-target")) $("pc-window-target").value = get("maa.pcWindowTarget", "");
  if ($("pc-input-mode")) $("pc-input-mode").value = get("maa.pcInputMode", "auto");
  syncProviderFields();
  state.logKeep = Number(get("maa.logKeep", "500")) || 500;
  state.logLevel = get("maa.logLevel", "info");
  $("log-keep").value = String(state.logKeep);
  $("log-level").value = state.logLevel;
}

async function startDaemon(silent = false) {
  if (!invoke || state.startingDaemon) return false;
  state.startingDaemon = true;
  renderTop();
  try {
    await invoke("start_daemon", { resourceDir: null });
    if (!silent) toast("maad 已自动启动并连接", "ok");
    await pollDaemon(true);
    return true;
  } catch (e) {
    if (!silent) {
      state.pageError = `启动 maad 失败：${errText(e)}`;
      toast(state.pageError, "err");
      renderTop();
    }
    return false;
  } finally {
    state.startingDaemon = false;
    renderTop();
  }
}

async function takeControl() {
  const a = state.authority;
  if (!a || state.busy) return;
  // Same-owner re-acquire (reopened GUI) reuses the existing lease and never stops a run.
  // A rotation (reset own lease, or take over CLI/AI) stops the run -> needs a second click.
  const rotate = !!a.owner && (a.owner !== "gui" || canWrite());
  const armKey = canWrite() ? "reset" : "takeover";
  if (rotate && !isArmed(armKey)) {
    arm(armKey);
    updateButtons();
    return;
  }
  state.armed = null;
  state.busy = true;
  updateButtons();
  try {
    state.epoch = await invoke("take_control", { expectedEpoch: rotate ? a.epoch : null });
    state.pageError = "";
    window.MaaSfx?.playArm?.();
    toast(rotate ? `已接管，epoch ${state.epoch}` : `已获得控制权，epoch ${state.epoch}`, "ok");
  } catch (e) {
    state.pageError = `获取控制权失败：${errText(e)}`;
    toast(state.pageError, "err");
  } finally {
    state.busy = false;
    await pollCoreNow();
    updateButtons();
  }
}

function bindEvents() {
  $("release-control").addEventListener("click", () => {
    if (!isArmed("release")) {
      arm("release");
      updateButtons();
      return;
    }
    state.armed = null;
    action("control.release", {}, () => {
      state.epoch = null;
      toast("已停止、清空待执行并释放控制权", "ok");
    });
  });
  $("take-control").addEventListener("click", () => takeControl());
  const coopGrantBtn = $("btn-coop-grant");
  if (coopGrantBtn) {
    coopGrantBtn.addEventListener("click", () => {
      action("control.coop_grant", {
        grantee: "ai",
        allowed_caps: ["input:tap", "input:swipe"],
        max_actions: 1,
        ttl_seconds: 300,
      }, () => toast("已授权 AI 一次安全直写（5 分钟内有效，控制权变更/撤销/kill switch 立即失效）", "ok"));
    });
  }
  const coopRevokeBtn = $("btn-coop-revoke");
  if (coopRevokeBtn) {
    coopRevokeBtn.addEventListener("click", () => {
      void runExclusiveOp("coop-revoke", async () => {
        try {
          await rpc("control.coop_revoke", {});
          toast("已撤销 AI 协作授权", "ok");
        } catch (e) {
          toast(`撤销协作授权失败：${errText(e)}`, "err");
        }
        await pollCoreNow();
      });
    });
  }
  $("btn-kill-switch").addEventListener("click", () => {
    // Two clicks, but deliberately no lease: anyone at the keyboard can pull the plug.
    if (!isArmed("kill")) {
      arm("kill");
      updateButtons();
      return;
    }
    state.armed = null;
    void runExclusiveOp("kill-switch", async () => {
      try {
        const r = await rpc("control.kill_switch", {});
        toast(`已关闭直写${r?.run_stopped ? "，已停止 AI 任务" : ""}${r?.ai_lease_revoked ? "，已撤销 AI 租约" : ""}`, "ok");
      } catch (e) {
        toast(`kill switch 失败：${errText(e)}`, "err");
      }
      await pollCoreNow();
    });
  });
  $("error-dismiss").addEventListener("click", () => {
    state.pageError = "";
    renderError();
  });
  if ($("btn-start-daemon")) {
    $("btn-start-daemon").addEventListener("click", () => void startDaemon(false));
  }
  $("refresh").addEventListener("click", () => {
    void runExclusiveOp("refresh", async () => {
      state.pageError = "";
      await pollDaemon(true);
      await pollCoreNow();
      $("refresh").title = `最近刷新 ${new Date().toLocaleTimeString("zh-CN", { hour12: false })}`;
    });
  });
  if ($("conn-provider")) {
    $("conn-provider").addEventListener("change", () => {
      state.surfaceHint = "";
      syncProviderFields();
      saveInputs();
      renderCore();
    });
  }
  if ($("btn-refresh-windows")) {
    $("btn-refresh-windows").addEventListener("click", () => {
      if ($("btn-refresh-windows").disabled) return;
      void runExclusiveOp("refresh-windows", async () => {
        try {
          const r = await rpc("core.discover_surfaces", { provider: "pc_window" });
          const targets = Array.isArray(r?.targets) ? r.targets : [];
          const picker = $("pc-window-picker");
          const pickerField = $("pc-window-picker-field");
          if (!picker || !pickerField) return;
          if (r?.supported === false) {
            toast("当前 daemon 非 Windows 主机，不支持原生窗口枚举", "warn");
            pickerField.hidden = true;
            return;
          }
          if (targets.length === 0) {
            toast("未发现可见的桌面窗口", "warn");
            pickerField.hidden = true;
            return;
          }
          picker.innerHTML = "";
          const ph = document.createElement("option");
          ph.value = "";
          ph.textContent = `请选择窗口（共 ${targets.length} 个）…`;
          picker.appendChild(ph);
          for (const t of targets) {
            const opt = document.createElement("option");
            opt.value = t.address || t.surface_id || "";
            opt.textContent = `${t.label || t.surface_id} (${opt.value})`;
            picker.appendChild(opt);
          }
          pickerField.hidden = false;
          toast(`已发现 ${targets.length} 个可见窗口`, "ok");
        } catch (e) {
          toast(`枚举窗口失败：${errText(e)}`, "err");
        }
      });
    });
  }
  if ($("pc-window-picker")) {
    $("pc-window-picker").addEventListener("change", () => {
      const val = $("pc-window-picker").value;
      if (val && $("pc-window-target")) {
        $("pc-window-target").value = val;
        saveInputs();
      }
    });
  }
  $("btn-connect").addEventListener("click", () => {
    saveInputs();
    const provider = $("conn-provider")?.value || "adb";
    let params;
    if (provider === "pc_window") {
      const target = $("pc-window-target")?.value.trim() || "";
      if (!target) {
        toast("请输入目标窗口标题或 hwnd:0x...", "err");
        return;
      }
      params = {
        provider: "pc_window",
        address: target,
        input_mode: $("pc-input-mode")?.value || "auto",
      };
    } else {
      params = {
        provider: "adb",
        adb_path: $("adb-path").value.trim(),
        serial: $("serial").value.trim(),
        touch_mode: $("touch-mode").value,
      };
    }
    action("core.connect", params, async () => {
      state.surfaceHint = "";
      toast(provider === "pc_window" ? "PC 窗口已连接" : "设备已连接", "ok");
      await pollDaemon(false);
      await loadCoreAll();
      await loadConfig(true);
    });
  });
  $("btn-disconnect").addEventListener("click", () =>
    action("core.disconnect", {}, () => {
      state.surfaceHint = "";
    }),
  );
  if ($("btn-probe")) {
    $("btn-probe").addEventListener("click", () => {
      if ($("btn-probe").disabled) return;
      void runExclusiveOp("probe", async () => {
        try {
          const r = await rpc("core.probe_surface", {});
          const warnings = Array.isArray(r?.warnings) ? r.warnings : [];
          if (r?.supported === false) {
            toast(`当前为 ${r.provider || "adb"} 模式，基础连通正常`, "ok");
            state.surfaceHint = "";
            renderCore();
            return;
          }
          const ms = r?.capture_latency_ms != null ? `${r.capture_latency_ms}ms` : "—";
          if (warnings.length > 0) {
            toast(`自检发现 ${warnings.length} 项告警（截屏 ${ms}）`, "warn");
            state.surfaceHint = warnings.join("；");
          } else {
            toast(`PC 窗口自检通过（截屏 ${ms}，无黑屏/UIPI 告警）`, "ok");
            state.surfaceHint = "";
          }
          renderCore();
        } catch (e) {
          toast(`自检失败：${errText(e)}`, "err");
        }
      });
    });
  }
  if ($("btn-bench")) {
    $("btn-bench").addEventListener("click", () => {
      if ($("btn-bench").disabled) return;
      void runExclusiveOp("bench", async () => {
        try {
          const r = await rpc("core.probe_surface", { bench_frames: 15 });
          const warnings = Array.isArray(r?.warnings) ? r.warnings : [];
          if (r?.supported === false) {
            toast(`当前为 ${r.provider || "adb"} 模式，不支持 PC 抓帧测速`, "warn");
            return;
          }
          const b = r?.benchmark;
          if (b) {
            const fps = typeof b.effective_fps === "number" ? b.effective_fps.toFixed(1) : "—";
            const avgDirty = typeof b.avg_dirty_tiles === "number" ? b.avg_dirty_tiles.toFixed(1) : "—";
            const summary = `抓帧测速（${b.frames_captured}/${b.frames_requested} 帧）：${fps} FPS · p50=${b.latency_ms_p50}ms · p95=${b.latency_ms_p95}ms · max=${b.latency_ms_max}ms · 黑帧=${b.black_frames} · 平均脏块=${avgDirty}/256`;
            state.surfaceHint = warnings.length ? `${summary}；告警：${warnings.join("；")}` : summary;
            renderCore();
            toast(summary, b.black_frames > 0 || warnings.length > 0 ? "warn" : "ok");
          } else {
            toast("抓帧测速未返回 benchmark 字段（请确认 daemon 已更新到 Wave 4+）", "warn");
          }
        } catch (e) {
          toast(`抓帧测速失败：${errText(e)}`, "err");
        }
      });
    });
  }
  if ($("btn-blackbox")) {
    $("btn-blackbox").addEventListener("click", () => {
      if ($("btn-blackbox").disabled) return;
      void runExclusiveOp("blackbox", async () => {
        try {
          const r = await rpc("core.dump_blackbox", { reason: "desktop_manual" });
          const count = r?.keyframes_written ?? 0;
          toast(`已导出黑盒关键帧（${count} 帧）：${r?.manifest_file || "blackbox"}`, "ok");
        } catch (e) {
          toast(`黑盒导出失败：${errText(e)}`, "err");
        }
      });
    });
  }
  $("btn-add-selected").addEventListener("click", () => addSelectedTasks());
  if ($("btn-enqueue-daily-recommended")) {
    $("btn-enqueue-daily-recommended").addEventListener("click", () => void enqueueRecommendedDaily());
  }
  $("btn-remove-pending").addEventListener("click", () => removeAllPending());
  $("btn-hide-finished").addEventListener("click", () => {
    for (const t of state.tasks) if (t.state !== "pending") state.hiddenTaskIds.add(t.task_id);
    renderQueue();
  });
  $("queue-filter").addEventListener("click", (e) => {
    const b = e.target.closest("button[data-qf]");
    if (!b) return;
    state.queueFilter = b.dataset.qf;
    renderQueue();
  });
  $("catalog-list").addEventListener("change", (e) => {
    const box = e.target.closest("input.catalog-check");
    if (!box) return;
    if (box.checked) state.selectedTaskTypes.add(box.dataset.taskType);
    else state.selectedTaskTypes.delete(box.dataset.taskType);
    renderPcTaskConfig();
  });
  if ($("daily-run-config")) {
    $("daily-run-config").addEventListener("change", (e) => {
      if (e.target.closest("input.daily-step-check")) renderPcTaskConfig();
    });
  }
  if ($("btn-sfx-toggle")) {
    $("btn-sfx-toggle").addEventListener("click", () => {
      const next = !MaaSfx.isEnabled();
      MaaSfx.setEnabled(next);
      if (next) MaaSfx.playSwitch();
      toast(next ? "已开启终端机械微音效" : "已静音终端微音效", "ok");
    });
  }
  if ($("ui-mode-switch")) {
    $("ui-mode-switch").addEventListener("click", (e) => {
      const btn = e.target.closest("button[data-ui-mode]");
      if (!btn) return;
      const next = btn.dataset.uiMode;
      if (document.body.dataset.uiMode === next) return;
      applyUiMode(next);
      toast(next === "daily" ? "已切换至「日常主页」" : "已切换至「调试运维」控制台", "ok");
    });
  }
  if ($("btn-preset-readonly")) {
    $("btn-preset-readonly").addEventListener("click", () => {
      if (selectTaskPreset(["SanityInspect", "AwardInspect", "InfrastInspect"], false)) {
        toast("已勾选只读体检组合（点击「添加所选任务」加入队列）", "ok");
      }
    });
  }
  if ($("btn-preset-safe-daily")) {
    $("btn-preset-safe-daily").addEventListener("click", () => {
      if (selectTaskPreset(["DailyRun"], true)) {
        toast("已勾选保守日常编排（非消耗项开启；请核对后点击「添加所选任务」）", "ok");
      }
    });
  }
  if ($("btn-preset-fight")) {
    $("btn-preset-fight").addEventListener("click", () => {
      if (selectTaskPreset(["GenericFight"], false)) {
        toast("已勾选 GenericFight，请确认关卡代号与次数后添加", "ok");
      }
    });
  }
  $("btn-refresh-queue").addEventListener("click", () => pollCoreNow());
  $("btn-start").addEventListener("click", () =>
    action("task.start", {}, (r) => {
      if (r?.run_id) onNewRun(r.run_id);
    }),
  );
  $("btn-pause").addEventListener("click", () => action("task.pause", {}));
  $("btn-resume").addEventListener("click", () => action("task.resume", {}));
  $("btn-stop").addEventListener("click", () =>
    action("task.stop", {}, () => {
      $("capture-result").className = "capture-result small warn";
      $("capture-result").textContent = "已停止；已发出的动作结果未知，请重新截图核对。";
      return diagnose();
    }),
  );
  $("recapture").addEventListener("click", () => capture());

  // settings
  for (const id of ["cfg-adb-path", "cfg-address", "cfg-log-level", "cfg-keep-frames"]) {
    $(id).addEventListener("input", () => {
      if (state.settingsMsg.kind === "ok") state.settingsMsg = { kind: "", text: "" };
      renderSettings();
    });
  }
  $("btn-config-refresh").addEventListener("click", () => {
    void runExclusiveOp("config-refresh", async () => {
      state.settingsMsg = { kind: "", text: "读取中…" };
      renderSettings();
      await loadConfig(true);
      if (state.settingsMsg.kind !== "err") {
        const cfg = state.config;
        state.settingsMsg = { kind: "ok", text: `已读取：log_level=${cfg?.log_level ?? "?"} · keep_frames=${cfg?.trace?.keep_frames ?? "?"}` };
        renderSettings();
      }
    });
  });
  $("btn-config-reset").addEventListener("click", () => {
    populateConfigForm(state.config);
    state.settingsMsg = { kind: "", text: "" };
    renderSettings();
  });
  $("btn-config-save").addEventListener("click", () => saveConfig());
  $("policy-grant").addEventListener("click", () => grantPolicy("auto_allow"));
  $("policy-deny").addEventListener("click", () => grantPolicy("auto_deny"));
  $("policy-grants").addEventListener("click", (e) => {
    const b = e.target.closest("button[data-revoke]");
    if (!b) return;
    const grantId = b.dataset.revoke;
    void runExclusiveOp(`revoke:${grantId}`, async () => {
      b.disabled = true;
      try { await rpc("policy.revoke", { grant_id: grantId }); toast("授权已撤销并立即生效", "ok"); await pollCoreNow(); }
      catch (err) { toast(`撤销失败：${errText(err)}`, "err"); }
      finally { b.disabled = false; }
    });
  });
  for (const id of AUTO_FORM_IDS) {
    const el = $(id);
    if (!el) continue;
    el.addEventListener("input", () => { state.automationDirty = true; });
    el.addEventListener("change", () => { state.automationDirty = true; });
  }
  $("auto-save").addEventListener("click", () => saveAutomation());
  $("btn-export-diagnosis").addEventListener("click", () => {
    void runExclusiveOp("export-diagnosis", async () => {
      try {
        const runId = state.diag?.run_summary?.run_id || currentRunId();
        const r = await rpc("diagnosis.export", runId ? { run_id: runId } : {});
        state.diagnosisExport = `已导出：${r.bundle_dir} · ${r.file_count} 个文件 · 脱敏检查通过`;
        toast("脱敏诊断包已导出（不含截图像素与凭据）", "ok");
      } catch (e) { state.diagnosisExport = `导出失败：${errText(e)}`; toast(state.diagnosisExport, "err"); }
      renderPolicy();
    });
  });

  $("task-queue").addEventListener("click", (e) => {
    const btn = e.target.closest("button[data-remove]");
    if (!btn || btn.disabled) return;
    action("task.remove", { task_id: Number(btn.dataset.remove) });
  });

  // trace view
  $("trace-body").addEventListener("click", (e) => {
    const actBtn = e.target.closest("button[data-row-act]");
    if (actBtn) {
      e.stopPropagation();
      const seq = Number(actBtn.dataset.seq);
      if (!Number.isFinite(seq)) return;
      selectTraceBySeq(seq);
      const t = findTraceBySeq(seq);
      if (!t) return;
      if (actBtn.dataset.rowAct === "preview" && t.frame_id) {
        void window.MaaDailyUI?.previewFrameById?.(
          t.frame_id,
          `TRACE #${t.seq} · ${t.node || ""}`,
          t,
        );
      } else if (actBtn.dataset.rowAct === "copy") {
        void copyText(JSON.stringify(t, null, 2), " NodeTrace JSON");
      }
      return;
    }
    const tr = e.target.closest("tr[data-seq]");
    if (!tr) return;
    selectTraceBySeq(Number(tr.dataset.seq));
  });
  $("trace-view").addEventListener("change", (e) => {
    state.traceView = e.target.value;
    const rid = viewRunId();
    const isExplicitRun = state.traceView !== "current" && state.traceView !== "all";
    if (!isExplicitRun) {
      state.historyTraces = { runId: null, items: [] };
    }
    void diagnose(rid || undefined);
    if (rid) {
      // Backfill a run that scrolled out of the session ring without letting MAX_TRACES evict it.
      const ticket = ++state.traceQueryRequest;
      safeRpc("trace.query", { run_id: rid, limit: 300, tail: true }).then((q) => {
        if (ticket !== state.traceQueryRequest || !Array.isArray(q?.traces)) return;
        if (isExplicitRun && state.traceView === rid) {
          state.historyTraces = { runId: rid, items: q.traces };
          renderTraces();
          renderLastAction();
        } else {
          ingestTraces(q.traces);
          renderLastAction();
        }
      });
    }
    renderTraces();
    renderLastAction();
  });
  $("trace-lock").addEventListener("change", (e) => {
    state.traceLocked = e.target.checked;
    if (state.traceLocked && state.traceView === "current") {
      const rid = currentRunId();
      if (rid) {
        state.traceView = rid;
        renderTraceViewSelect();
      }
    }
  });
  $("trace-clear").addEventListener("click", () => {
    state.traceClearedSeq = state.traces.length ? state.traces[state.traces.length - 1].seq : 0;
    state.selectedTraceSeq = null;
    renderTraces();
    toast("已清空本窗口 trace 视图（daemon 与 trace.jsonl 不变）");
  });
  $("copy-trace").addEventListener("click", (e) => {
    e.preventDefault();
    const t = findTraceBySeq(state.selectedTraceSeq);
    if (t) copyText(JSON.stringify(t, null, 2), " NodeTrace JSON");
  });
  if ($("btn-preview-trace-frame")) {
    $("btn-preview-trace-frame").addEventListener("click", (e) => {
      e.preventDefault();
      const t = findTraceBySeq(state.selectedTraceSeq);
      if (t?.frame_id) {
        void window.MaaDailyUI?.previewFrameById?.(
          t.frame_id,
          `TRACE #${t.seq} · ${t.node || ""}`,
          t,
        );
      }
    });
  }
  $("diagnosis").addEventListener("click", (e) => {
    const b = e.target.closest("button[data-copy]");
    if (!b || !state.diag) return;
    if (b.dataset.copy === "diag-json") copyText(JSON.stringify({ query: state.diag.query, run_summary: state.diag.run_summary, diagnostic: state.diag.diagnostic }, null, 2), "诊断 JSON");
    else copyText(diagnosisText(), "诊断原文");
  });

  // streams
  document.querySelectorAll(".tab").forEach((btn) => {
    btn.addEventListener("click", () => {
      state.tab = btn.dataset.tab;
      document.querySelectorAll(".tab").forEach((b) => b.classList.toggle("active", b === btn));
      $("events-view").hidden = state.tab !== "events";
      $("logs-view").hidden = state.tab !== "logs";
      $("log-level").disabled = state.tab !== "logs";
    });
  });
  $("log-search").addEventListener("input", (e) => {
    state.logQuery = e.target.value.trim();
    renderLogs();
    renderEvents();
  });
  $("log-level").addEventListener("change", (e) => {
    state.logLevel = e.target.value;
    saveInputs();
    renderLogs();
  });
  $("log-keep").addEventListener("change", (e) => {
    state.logKeep = Number(e.target.value) || 500;
    saveInputs();
    trimLogs();
    renderLogs();
  });
  $("log-pause").addEventListener("change", (e) => {
    state.logPaused = e.target.checked;
    if (!state.logPaused) {
      renderLogs();
      renderEvents();
    }
  });
  $("log-copy").addEventListener("click", () => {
    if (state.tab === "logs") {
      copyText(visibleLogs().map((r) => `${r.ts} #${r.seq} [${r.level}] ${r.target} ${r.message}`).join("\n"), `日志（${visibleLogs().length} 行）`);
    } else {
      copyText(visibleEvents().map((ev) => JSON.stringify(ev)).join("\n"), `事件 JSONL（${visibleEvents().length} 行）`);
    }
  });
  $("log-clear").addEventListener("click", () => {
    if (state.tab === "logs") {
      state.logsClearedSeq = state.maxLogSeq;
      renderLogs();
    } else {
      state.events = [];
      state.seenEvents.clear();
      renderEvents();
    }
  });
}

function openTraceForRun(runId) {
  applyUiMode("debug");
  if (!runId) {
    renderTraces();
    return;
  }
  state.traceView = runId;
  renderTraceViewSelect();
  const sel = $("trace-view");
  if (sel) {
    const hasOpt = [...sel.options].some((o) => o.value === runId);
    sel.value = hasOpt ? runId : "current";
    sel.dispatchEvent(new Event("change", { bubbles: true }));
  } else {
    void diagnose(runId);
    renderTraces();
  }
  $("trace-wrap")?.scrollIntoView({ behavior: "smooth", block: "nearest" });
}

window.MaaDesktopBridge = {
  state,
  rpc,
  safeRpc,
  action,
  takeControl,
  capture,
  pollCoreNow,
  pollDaemon,
  canWrite,
  errText,
  toast,
  esc,
  runExclusiveOp,
  onNewRun,
  saveInputs,
  syncProviderFields,
  buildGenericFightParams,
  findTraceBySeq,
  visibleTraces,
  selectTraceBySeq,
  applyUiMode,
  openTraceForRun,
  updateButtons,
  renderCore,
  renderQueue,
  renderTraces,
  renderEvents,
  renderLogs,
  renderDiagnosis,
  fmtTime,
  shortRun,
  LABELS,
  STATE_LABELS,
  OWNER_LABELS,
};

window.addEventListener("DOMContentLoaded", () => {
  initInputs();
  bindEvents();
  window.MaaDailyUI?.init?.(window.MaaDesktopBridge);
  window.MaaDebugUI?.init?.(window.MaaDesktopBridge);
  $("log-level").disabled = true; // events tab is active first
  renderTraceViewSelect();
  renderTraces();
  renderLogs();
  renderEvents();
  renderCatalog();
  renderQueue();
  renderCore();
  renderTop();

  if (!invoke) {
    state.pageError = "不在 Tauri 运行时中（请使用 cargo tauri dev 或重新构建的 maa-desktop.exe）";
    renderCore();
    return;
  }
  pollDaemon(true);
  state.timers.push(setInterval(() => pollDaemon(false), 2000));
  state.timers.push(setInterval(() => pollCoreNow(), 1000));
  state.timers.push(setInterval(() => pollStream(), 300));
});

window.addEventListener("beforeunload", () => {
  for (const timer of state.timers) clearInterval(timer);
});
