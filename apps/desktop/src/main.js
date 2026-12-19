// M1 minimal GUI controller: attaches to maad through Tauri commands only.
// Token stays in the Rust backend; this script only sees JSON-RPC results and stream frames.
const invoke = window.__TAURI__?.core?.invoke;

const $ = (id) => document.getElementById(id);
const esc = (value) =>
  String(value ?? "").replace(/[&<>"']/g, (ch) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[ch]));

const MAX_TRACES = 300;
const MAX_LOGS = 500;
const MAX_EVENTS = 300;

const state = {
  epoch: null, authority: null, diagnosisRequest: 0,
  daemon: null,
  status: null,
  tasks: [],
  catalog: [],
  selectedTaskTypes: new Set(["StartUp"]),
  traces: [],
  logs: [],
  events: [],
  maxLogSeq: 0,
  seenLogs: new Set(),
  seenTraces: new Set(),
  seenEvents: new Set(),
  selectedTraceSeq: null,
  lastEvent: null,
  lastPid: null,
  busy: false,
  pageError: "",
  stream: { connected: false, last_error: null },
  pollingDaemon: false,
  pollingCore: false,
  pollingStream: false,
  pollingConfig: false,
  corePollScheduled: false,
  timers: [],
  tab: "events",
  config: null,
  settingsMsg: { kind: "", text: "" },
};

function fmtTime(ts) {
  if (!ts) return "--:--:--";
  const d = new Date(ts);
  if (Number.isNaN(d.getTime())) return String(ts).slice(11, 19) || String(ts);
  return d.toLocaleTimeString("zh-CN", { hour12: false });
}

function fmtNum(n, digits = 1) {
  return typeof n === "number" && Number.isFinite(n) ? n.toFixed(digits) : "";
}

function renderError() {
  const errs = [];
  if (state.pageError) errs.push(state.pageError);
  const le = state.status?.last_error;
  if (le) {
    errs.push(`[${le.maa_code || "Error"}${le.retriable ? " · 可重试" : ""}] ${le.message || ""}`);
  }
  if (!state.daemon?.connected && state.daemon?.last_error) {
    errs.push(`daemon: ${state.daemon.last_error}`);
  }
  const box = $("error-banner");
  if (!errs.length) {
    box.hidden = true;
    $("error-text").textContent = "";
  } else {
    box.hidden = false;
    $("error-text").textContent = errs.join("  |  ");
  }
}

function renderStreamPill() {
  const pill = $("stream-pill");
  let cls = "warn";
  let text = "事件流 重连中";
  if (!state.daemon?.connected) {
    cls = "warn";
    text = "事件流 等待 daemon";
  } else if (state.stream.connected) {
    cls = "ok";
    text = "事件流 已连接";
  }
  pill.className = `pill ${cls}`;
  pill.textContent = text;
  pill.title = state.stream.last_error ? `events.subscribe: ${state.stream.last_error}` : "events.subscribe 推送流已连接";
}

function renderTop() {
  const d = state.daemon;
  if (!d) {
    $("dot").className = "dot warn";
    $("phase").textContent = "探测中…";
    $("daemon-version").textContent = "daemon —";
    $("resource-info").textContent = "resource —";
    $("resource-info").title = "";
    renderStreamPill();
    return;
  }
  if (d.connected) {
    $("dot").className = "dot ok";
    $("phase").textContent = "已连接";
    const proto = d.protocol_version != null ? ` (协议 v${d.protocol_version})` : "";
    $("daemon-version").textContent = `daemon ${d.daemon_version || "?"}${proto} · pid ${d.pid ?? "?"}`;
    const r = d.resource || {};
    const ocr = r.ocr || {};
    const ocrText = ocr.rec_version ? ` · OCR ${ocr.rec_version}` : "";
    const text =
      `resource ${r.client_variant ?? "?"} · ${r.node_count ?? "?"} 节点 / ${r.template_count ?? "?"} 模板` +
      (r.warnings != null ? ` · ${r.warnings} 警告` : "") +
      ocrText;
    $("resource-info").textContent = text;
    $("resource-info").title = text;
  } else if (d.phase === "no_discovery") {
    $("dot").className = "dot warn";
    $("phase").textContent = "daemon 未运行";
    $("daemon-version").textContent = "等待启动 maad…";
    $("resource-info").textContent = "每 2 秒自动探测发现文件";
    $("resource-info").title = "";
  } else {
    $("dot").className = "dot err";
    $("phase").textContent = "daemon 不可达";
    $("daemon-version").textContent = `pid ${d.pid ?? "?"} · ${d.ws_url ?? ""}`;
    $("resource-info").textContent = "等待 daemon 重启并自动重连…";
    $("resource-info").title = "";
  }
  renderStreamPill();
}

const STATE_LABELS = {
  idle: "空闲",
  connecting: "连接中",
  connected: "已连接",
  running: "运行中",
  paused: "已暂停",
  error: "错误",
};

function renderCore() {
  const st = state.status?.state || "unknown";
  const badge = $("core-state");
  badge.textContent = st === "unknown" ? "—" : `${STATE_LABELS[st] || st} · ${st}`;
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

  const run = state.status?.current_run;
  $("current-run").textContent = run ? `#${run.task_id} ${run.task_type} · ${run.run_id}` : "—";
  $("current-run").title = run ? run.run_id : "";
  $("current-node").textContent = run ? `${run.paused ? "⏸ " : ""}${run.node || "…"}` : "—";
  $("current-node").title = $("current-node").textContent;
  $("last-event").textContent = state.lastEvent ? `#${state.lastEvent.seq} ${state.lastEvent.kind}` : "—";

  renderError();
  updateButtons();
}

function canWrite() {
  return !!state.daemon?.connected && state.authority?.owner === "gui" && state.epoch === state.authority.epoch;
}
function renderAuthority() {
  const a = state.authority;
  $("authority").textContent = canWrite() ? "已控制 · " + state.epoch : "只读 · " + (a?.owner || "未分配");
  $("release-control").disabled = state.busy;
  $("recapture").disabled = !canWrite() || state.busy || state.status?.state !== "connected";
  $("release-control").hidden = !canWrite();
  $("take-control").disabled = !state.daemon?.connected || !a || state.busy;
  $("take-control").textContent = a?.owner && a.owner !== "gui" ? "接管并停止原任务" : canWrite() ? "重置租约并停止任务" : "获取控制权";
}
async function diagnose(runId) {
  const ticket = ++state.diagnosisRequest;
  const result = await safeRpc("trace.query", { ...(runId ? { run_id: runId } : {}), limit: 1 });
  if (ticket !== state.diagnosisRequest) return;
  const d = result?.diagnostic;
  const el = $("diagnosis");
  if (!d) {
    el.textContent = result ? "暂无运行诊断" : "诊断读取失败，检查 daemon 连接";
    return;
  }
  const a = d.last_device_action;
  const rejected = (d.candidates || []).filter(c => !c.matched).map(c => c.target + " · " + (c.reason || "未知")).join("，");
  el.textContent = [
    [result.run_summary?.task_type, result.run_summary?.status, "最后命中 " + (d.last_successful_node || "—"), "首个失败 " + (d.first_failed_node || "—")].join("  /  "),
    d.evidence || d.branch_reason,
    rejected && "淘汰 " + rejected,
    a && [d.last_device_node, a.dispatch_status, a.verification, (a.pre_frame_id || "?") + " → " + (a.post_frame_id || "?"), fmtNum(a.dispatch_ms) + " ms"].join("  ·  "),
    (d.evidence_missing ? "证据不完整 · " : "") + d.recovery
  ].filter(Boolean).join("\n");
}
function updateButtons() {
  renderAuthority();
  const daemonOk = !!state.daemon?.connected;
  const st = state.status?.state || "unknown";
  const busy = state.busy || !canWrite();
  const hasPending = state.tasks.some((t) => t.state === "pending");

  $("btn-connect").disabled = !daemonOk || busy || ["connected", "connecting", "running", "paused"].includes(st);
  $("btn-disconnect").disabled = !daemonOk || busy || st === "idle" || st === "unknown";
  $("btn-add-selected").disabled = !daemonOk || busy || ["connecting", "running", "paused"].includes(st);
  $("btn-refresh-queue").disabled = !daemonOk || state.busy;
  $("btn-start").disabled = !daemonOk || busy || st !== "connected" || !hasPending;
  $("btn-pause").disabled = !daemonOk || busy || st !== "running";
  $("btn-resume").disabled = !daemonOk || busy || st !== "paused";
  $("btn-stop").disabled = !daemonOk || busy || !["running", "paused"].includes(st);
  renderSettings();
}

function renderSettings() {
  const cfg = state.config;
  const r = state.daemon?.resource || {};
  const ocr = r.ocr || {};
  const variant = cfg?.client_variant || r.client_variant || "—";
  const root = cfg?.resource_root || r.root || "—";
  const counts =
    r.node_count != null || r.template_count != null
      ? `${r.node_count ?? "?"} 节点 / ${r.template_count ?? "?"} 模板${r.warnings != null ? ` · ${r.warnings} 警告` : ""}`
      : "—";
  const ocrText = [ocr.rec_version, ocr.det_version].filter(Boolean).join(" / ") || "—";
  $("cfg-variant").textContent = variant;
  $("cfg-variant").title = variant;
  $("cfg-resource-root").textContent = root;
  $("cfg-resource-root").title = root;
  $("cfg-resource-counts").textContent = counts;
  $("cfg-resource-counts").title = counts;
  $("cfg-ocr").textContent = ocrText;
  $("cfg-ocr").title = ocrText;
  const traceDir = cfg?.trace?.trace_dir || "—";
  $("cfg-trace-dir").textContent = traceDir;
  $("cfg-trace-dir").title = traceDir;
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
  $("btn-config-refresh").disabled = !daemonOk || state.busy;
  $("btn-config-save").disabled = !daemonOk || state.busy || !canWrite();
}

function populateConfigForm(cfg) {
  $("cfg-adb-path").value = cfg?.connection?.adb_path || $("adb-path").value.trim() || "";
  $("cfg-address").value = cfg?.connection?.address || $("serial").value.trim() || "";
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
    state.pageError = `config.get 失败: ${String(e)}`;
    state.settingsMsg = { kind: "err", text: `读取配置失败：${String(e)}` };
    renderCore();
    renderSettings();
  } finally {
    state.pollingConfig = false;
  }
}

async function saveConfig() {
  if (state.busy) return;
  const adbPath = $("cfg-adb-path").value.trim();
  const address = $("cfg-address").value.trim();
  const logLevel = $("cfg-log-level").value;
  const rawFrames = $("cfg-keep-frames").value.trim();
  const frames = Number(rawFrames);
  if (!rawFrames || !Number.isFinite(frames)) {
    state.pageError = "config.patch 失败: trace.keep_frames 必须是数字";
    state.settingsMsg = { kind: "err", text: "保存失败：trace.keep_frames 必须是数字" };
    renderCore();
    renderSettings();
    return;
  }
  const patch = {
    connection: {
      adb_path: adbPath || null,
      address,
      config: state.config?.connection?.config || "",
    },
    log_level: logLevel,
    trace: { keep_frames: frames },
  };
  state.busy = true;
  state.pageError = "";
  state.settingsMsg = { kind: "", text: "保存中…" };
  renderCore();
  renderQueue();
  renderSettings();
  try {
    const updated = await rpc("config.patch", { patch });
    state.config = updated;
    await loadConfig(false);
    const readback = state.config || updated;
    populateConfigForm(readback);
    if (adbPath) $("adb-path").value = adbPath;
    if (address) $("serial").value = address;
    saveInputs();
    const conn = readback.connection;
    state.settingsMsg = {
      kind: "ok",
      text:
        `已保存并回读：log_level=${readback.log_level} · keep_frames=${readback.trace?.keep_frames}` +
        ` · connection=${conn ? `${conn.adb_path || "adb"} @ ${conn.address || "—"}` : "null"}`,
    };
  } catch (e) {
    state.pageError = `config.patch 失败: ${String(e)}`;
    state.settingsMsg = { kind: "err", text: `保存失败：${String(e)}` };
  } finally {
    state.busy = false;
    await pollCoreNow();
    renderCore();
    renderQueue();
    renderSettings();
  }
}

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
      const impl = entry.implemented
        ? `<span class="impl">已实现</span>`
        : `<span class="unimpl">未实现（不可启动）</span>`;
      const checked = state.selectedTaskTypes.has(entry.type) ? "checked" : "";
      const disabled = entry.implemented ? "" : "disabled";
      return `<label class="catalog-item"><span><input id="task-check-${esc(entry.type)}" type="checkbox" class="catalog-check" data-task-type="${esc(entry.type)}" ${checked} ${disabled} /> <b>${esc(entry.type)}</b> <span class="muted small">${esc(entry.display_name || "")}</span></span>${impl}</label>`;
    })
    .join("");
}

async function addSelectedTasks() {
  const selected = state.catalog.filter((entry) => entry.implemented && state.selectedTaskTypes.has(entry.type)).map((entry) => entry.type);
  if (!selected.length) {
    state.pageError = "请先勾选至少一个已实现的任务";
    renderCore();
    return;
  }
  for (const type of selected) {
    const params = type === "StartUp" ? { start_game_enabled: false } : {};
    const ok = await action("task.append", { type, params });
    if (!ok) break;
  }
}

function renderQueue() {
  const list = $("task-queue");
  $("queue-count").textContent = state.tasks.length ? `${state.tasks.length} 项` : "";
  if (!state.tasks.length) {
    list.innerHTML = `<li class="queue-empty">队列为空（勾选任务后点击“添加所选任务到队列”）</li>`;
    updateButtons();
    return;
  }
  const canEdit = canWrite() && !["connecting", "running", "paused"].includes(state.status?.state || "unknown") && !state.busy;
  list.innerHTML = state.tasks
    .map((t) => {
      const params = t.params ? JSON.stringify(t.params) : "{}";
      const remove =
        t.state === "pending"
          ? `<button data-remove="${t.task_id}" ${canEdit ? "" : "disabled"}>移除</button>`
          : "";
      return `<li class="queue-item">
        <div class="main">
          <div><b>#${t.task_id} ${esc(t.task_type)}</b> <span class="muted small">${esc(t.state)}</span></div>
          <div class="meta">${esc(params)}</div>
        </div>${remove}
      </li>`;
    })
    .join("");
  updateButtons();
}

function renderTraceDetail() {
  const el = $("trace-detail");
  const trace = state.traces.find((t) => t.seq === state.selectedTraceSeq);
  if (!trace) {
    el.textContent = "点击上方任意一行查看完整 trace";
    return;
  }
  el.textContent = JSON.stringify(trace, null, 2);
}

function renderTraces() {
  const wrap = $("trace-wrap");
  const tbody = $("trace-body");
  const nearBottom = wrap.scrollHeight - wrap.scrollTop - wrap.clientHeight < 48;
  const prevScroll = wrap.scrollTop;
  $("trace-count").textContent = `${state.traces.length} 条`;
  if (!state.traces.length) {
    tbody.innerHTML = `<tr class="empty-row"><td colspan="7">暂无 NodeTrace（运行任务后显示）</td></tr>`;
  } else {
    tbody.innerHTML = state.traces
      .map((t) => {
        const d = t.decision || {};
        const a = t.action;
        const obs = t.observation || {};
        const outcome = d.outcome || "—";
        const actionText = a ? `${a.kind}${a.ok ? " ✓" : " ✗"}` : "—";
        const cls = [];
        if (t.seq === state.selectedTraceSeq) cls.push("selected");
        if (outcome === "error" || (a && a.ok === false)) cls.push("error");
        else if (outcome === "matched") cls.push("matched");
        else if (outcome === "unmatched") cls.push("unmatched");
        const elapsed = fmtNum(obs.elapsed_ms);
        return `<tr data-seq="${t.seq}" class="${cls.join(" ")}">
          <td>${t.seq}</td>
          <td title="${esc(t.node)}">${esc(t.node)}</td>
          <td>${t.attempt ?? ""}</td>
          <td>${esc(outcome)}</td>
          <td title="${esc(d.reason_code)}">${esc(d.reason_code || "")}</td>
          <td title="${esc(actionText)}">${esc(actionText)}</td>
          <td>${elapsed ? `${elapsed} ms` : ""}</td>
        </tr>`;
      })
      .join("");
  }
  if (nearBottom) wrap.scrollTop = wrap.scrollHeight;
  else wrap.scrollTop = prevScroll;
  renderTraceDetail();
}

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
      return `node=${d.node ?? "?"} attempt=${d.attempt ?? "?"} ${d.decision?.outcome ?? "?"}/${d.decision?.reason_code ?? "?"}` +
        (d.action ? ` action=${d.action.kind} ok=${d.action.ok}` : "");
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

function renderEvents() {
  const el = $("events-view");
  const nearBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 36;
  const prevScroll = el.scrollTop;
  $("event-count").textContent = state.events.length ? `(${state.events.length})` : "";
  if (!state.events.length) {
    el.innerHTML = `<div class="stream-empty">等待结构化事件（state.changed / run.finished / node.trace …）</div>`;
  } else {
    el.innerHTML = state.events
      .map((ev) => {
        return `<div class="stream-line"><span class="ts">${fmtTime(ev.ts)}</span> <span class="kind">#${ev.seq} ${esc(ev.kind)}</span> ${esc(summarizeEvent(ev))}</div>`;
      })
      .join("");
  }
  if (nearBottom) el.scrollTop = el.scrollHeight;
  else el.scrollTop = prevScroll;
}

function renderLogs() {
  const el = $("logs-view");
  const nearBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 36;
  const prevScroll = el.scrollTop;
  $("log-count").textContent = state.logs.length ? `(${state.logs.length})` : "";
  if (!state.logs.length) {
    el.innerHTML = `<div class="stream-empty">暂无可显示日志</div>`;
  } else {
    el.innerHTML = state.logs
      .map((rec) => {
        const lvl = String(rec.level || "info").toLowerCase();
        return `<div class="stream-line level-${esc(lvl)}"><span class="ts">${fmtTime(rec.ts)}</span> #${rec.seq} [${esc(lvl)}] ${esc(rec.target)} ${esc(rec.message)}</div>`;
      })
      .join("");
  }
  if (nearBottom) el.scrollTop = el.scrollHeight;
  else el.scrollTop = prevScroll;
}

async function rpc(method, params = {}) {
  if (!invoke) throw new Error("不在 Tauri 运行时中");
  return await invoke("rpc_call_proxy", { method, params, commandId: Array.from(crypto.getRandomValues(new Uint8Array(16)), b => b.toString(16).padStart(2, "0")).join("") });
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

function setBusy(busy) {
  state.busy = busy;
  renderCore();
  renderQueue();
}

async function action(method, params = {}, after) {
  if (state.busy) return false;
  state.busy = true;
  state.pageError = "";
  renderCore();
  renderQueue();
  let ok = true;
  try {
    const result = await rpc(method, params);
    if (after) await after(result);
  } catch (e) {
    ok = false;
    state.pageError = `${method} 失败: ${String(e)}`;
  } finally {
    state.busy = false;
    await pollCoreNow();
    renderCore();
    renderQueue();
  }
  return ok;
}

function addTrace(trace) {
  if (!trace || trace.seq == null) return;
  if (state.seenTraces.has(trace.seq)) return;
  state.seenTraces.add(trace.seq);
  state.traces.push(trace);
  state.traces.sort((a, b) => a.seq - b.seq);
  if (state.traces.length > MAX_TRACES) state.traces.splice(0, state.traces.length - MAX_TRACES);
  renderTraces();
}

function mergeTraces(list) {
  let changed = false;
  for (const t of list) {
    if (!t || t.seq == null || state.seenTraces.has(t.seq)) continue;
    state.seenTraces.add(t.seq);
    state.traces.push(t);
    changed = true;
  }
  if (!changed) return;
  state.traces.sort((a, b) => a.seq - b.seq);
  if (state.traces.length > MAX_TRACES) state.traces.splice(0, state.traces.length - MAX_TRACES);
  renderTraces();
}

function addLog(rec) {
  if (!rec || rec.seq == null) return false;
  if (state.seenLogs.has(rec.seq)) return false;
  state.seenLogs.add(rec.seq);
  state.maxLogSeq = Math.max(state.maxLogSeq, rec.seq);
  state.logs.push(rec);
  return true;
}

function mergeLogs(list) {
  let changed = false;
  for (const rec of list) changed = addLog(rec) || changed;
  if (!changed) return;
  state.logs.sort((a, b) => a.seq - b.seq);
  if (state.logs.length > MAX_LOGS) state.logs.splice(0, state.logs.length - MAX_LOGS);
  renderLogs();
}

function handleEvent(ev) {
  if (!ev || ev.seq == null) return;
  const key = `${ev.kind}:${ev.seq}`;
  if (state.seenEvents.has(key)) return;
  state.seenEvents.add(key);
  state.events.push(ev);
  if (state.events.length > MAX_EVENTS) state.events.splice(0, state.events.length - MAX_EVENTS);
  state.lastEvent = ev;
  renderEvents();
  renderCore();
  if (ev.kind === "node.trace" && ev.data && ev.data.seq != null) addTrace(ev.data);
  if (["state.changed", "connection.changed", "run.finished", "task.started", "task.finished", "task.paused", "task.resumed"].includes(ev.kind)) {
    scheduleCorePoll();
  }
  if (ev.kind === "run.finished") {
    void diagnose(ev.run_id || ev.data?.run_id);
    setTimeout(async () => {
      const traces = await safeRpc("trace.last", { limit: 150 });
      if (Array.isArray(traces)) mergeTraces(traces);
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
  state.status = null;
  state.tasks = [];
  state.traces = [];
  state.logs = [];
  state.events = [];
  state.maxLogSeq = 0;
  state.seenLogs = new Set();
  state.seenTraces = new Set();
  state.seenEvents = new Set();
  state.selectedTraceSeq = null;
  state.lastEvent = null;
  state.config = null;
  state.settingsMsg = { kind: "", text: "" };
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
    safeRpc("trace.last", { limit: 150 }),
  ]);
  if (st) state.status = st;
  if (Array.isArray(tasks)) state.tasks = tasks;
  if (Array.isArray(catalog)) state.catalog = catalog;
  if (Array.isArray(logs)) mergeLogs(logs);
  if (Array.isArray(traces)) mergeTraces(traces);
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
      $("diagnosis").textContent = d.connected ? "正在读取诊断…" : "等待 daemon 重连";
    }
    renderTop();
    if (d.connected) {
      const pid = d.pid ?? null;
      if (changed) resetCoreData();
      const firstAttach = state.lastPid === null;
      state.lastPid = pid;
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
    if (st) state.status = st;
    const tasks = await safeRpc("task.list", {});
    if (Array.isArray(tasks)) state.tasks = tasks;
    const logs = await safeRpc("log.query", { since_seq: state.maxLogSeq, limit: 200 });
    if (Array.isArray(logs) && logs.length) mergeLogs(logs);
    const runNow = st?.current_run?.run_id || null;
    if (prevRun !== runNow) {
      void diagnose(runNow || prevRun);
      const traces = await safeRpc("trace.last", { limit: 150 });
      if (Array.isArray(traces)) mergeTraces(traces);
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
      if (Array.isArray(d.items)) {
        for (const frame of d.items) {
          if (frame.method === "event") handleEvent(frame.params);
          else if (frame.method === "log") {
            if (addLog(frame.params)) {
              state.logs.sort((a, b) => a.seq - b.seq);
              if (state.logs.length > MAX_LOGS) state.logs.splice(0, state.logs.length - MAX_LOGS);
              renderLogs();
            }
          }
        }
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

function saveInputs() {
  try {
    localStorage.setItem("maa.adbPath", $("adb-path").value.trim());
    localStorage.setItem("maa.serial", $("serial").value.trim());
    localStorage.setItem("maa.touchMode", $("touch-mode").value);
  } catch (_) {
    // ignore storage failure
  }
}

function initInputs() {
  try {
    $("adb-path").value = localStorage.getItem("maa.adbPath") || "D:\\MuMuPlayer\\nx_main\\adb.exe";
    $("serial").value = localStorage.getItem("maa.serial") || "127.0.0.1:16384";
    $("touch-mode").value = localStorage.getItem("maa.touchMode") || "auto";
  } catch (_) {
    $("adb-path").value = "D:\\MuMuPlayer\\nx_main\\adb.exe";
    $("serial").value = "127.0.0.1:16384";
    $("touch-mode").value = "auto";
  }
}

function bindEvents() {
  $("release-control").addEventListener("click", () => action("control.release", {}, () => { state.epoch = null; }));
  $("take-control").addEventListener("click", async () => {
    const a = state.authority;
    if (!a || state.busy) return;
    const rotate = !!a.owner && (a.owner !== "gui" || canWrite());
    state.busy = true;
    updateButtons();
    try {
      state.epoch = await invoke("take_control", { expectedEpoch: rotate ? a.epoch : null });
      state.pageError = "";
    } catch (e) { state.pageError = String(e); }
    finally { state.busy = false; await pollCoreNow(); updateButtons(); }
  });
  $("refresh").addEventListener("click", async () => {
    state.pageError = "";
    await pollDaemon(true);
    await pollCoreNow();
    $("refresh").title = `最近刷新 ${new Date().toLocaleTimeString("zh-CN", { hour12: false })}`;
  });
  $("btn-connect").addEventListener("click", () => {
    saveInputs();
    const params = {
      adb_path: $("adb-path").value.trim(),
      serial: $("serial").value.trim(),
      touch_mode: $("touch-mode").value,
    };
    action("core.connect", params, async () => {
      await pollDaemon(false);
      await loadCoreAll();
      await loadConfig(true);
    });
  });
  $("btn-disconnect").addEventListener("click", () => action("core.disconnect", {}));
  $("btn-add-selected").addEventListener("click", () => addSelectedTasks());
  $("catalog-list").addEventListener("change", (e) => {
    const box = e.target.closest("input.catalog-check");
    if (!box) return;
    if (box.checked) state.selectedTaskTypes.add(box.dataset.taskType);
    else state.selectedTaskTypes.delete(box.dataset.taskType);
  });
  $("btn-refresh-queue").addEventListener("click", () => pollCoreNow());
  $("btn-start").addEventListener("click", () => action("task.start", {}));
  $("btn-pause").addEventListener("click", () => action("task.pause", {}));
  $("btn-resume").addEventListener("click", () => action("task.resume", {}));
  $("btn-stop").addEventListener("click", () => action("task.stop", {}, () => {
    $("capture-result").textContent = "执行已停止，已发动作结果未知，请重新截图核对。";
    return diagnose();
  }));
  $("recapture").addEventListener("click", () => action("core.screenshot", {}, frame => {
    $("capture-result").textContent = "新帧 " + frame.frame_id + " · " + frame.path;
  }));
  $("btn-config-refresh").addEventListener("click", async () => {
    state.pageError = "";
    state.settingsMsg = { kind: "", text: "读取中…" };
    renderCore();
    renderSettings();
    await loadConfig(true);
    if (state.settingsMsg.kind !== "err") {
      const cfg = state.config;
      state.settingsMsg = {
        kind: "ok",
        text: `已读取配置：log_level=${cfg?.log_level ?? "?"} · keep_frames=${cfg?.trace?.keep_frames ?? "?"}`,
      };
      renderSettings();
    }
  });
  $("btn-config-save").addEventListener("click", () => saveConfig());

  $("task-queue").addEventListener("click", (e) => {
    const btn = e.target.closest("button[data-remove]");
    if (!btn || btn.disabled) return;
    const taskId = Number(btn.dataset.remove);
    action("task.remove", { task_id: taskId });
  });

  $("trace-body").addEventListener("click", (e) => {
    const tr = e.target.closest("tr[data-seq]");
    if (!tr) return;
    state.selectedTraceSeq = Number(tr.dataset.seq);
    void diagnose(state.traces.find(t => t.seq === state.selectedTraceSeq)?.run_id);
    renderTraces();
  });

  document.querySelectorAll(".tab").forEach((btn) => {
    btn.addEventListener("click", () => {
      state.tab = btn.dataset.tab;
      document.querySelectorAll(".tab").forEach((b) => b.classList.toggle("active", b === btn));
      $("events-view").hidden = state.tab !== "events";
      $("logs-view").hidden = state.tab !== "logs";
    });
  });
}

window.addEventListener("DOMContentLoaded", () => {
  initInputs();
  bindEvents();
  renderTraces();
  renderLogs();
  renderEvents();
  renderCatalog();
  renderQueue();
  renderCore();
  renderTop();

  if (!invoke) {
    state.pageError = "不在 Tauri 运行时中（请使用 cargo tauri dev 或 maa-desktop.exe）";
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