// maa-rs desktop console: attaches to maad through Tauri commands only.
// Loaded after desktop-state.js and desktop-render.js (classic global scope).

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

// ------------------------------------------------------------------ policy / automation / config actions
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
    const localHm = $("auto-time").value || "08:00";
    const firstSchedule = {
      ...(prevSchedules[0] || { id: "default", time_utc: "00:00" }),
      enabled,
      time_local: localHm,
      time_utc: prevSchedules[0]?.time_utc || "00:00",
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
      state.automation = { ...r.config, last_result: r.last_result, next_run: r.next_run, next_shift: r.next_shift, next_infrast: r.next_infrast, upcoming: r.upcoming, last_webhook: r.last_webhook, local_timezone: r.local_timezone };
      state.automationDirty = false;
      toast("自动化配置已保存；执行仍受 Policy/租约/预算限制", "ok");
      await pollCoreNow();
    } catch (e) {
      $("policy-panel").open = true;
      toast(`保存自动化失败：${errText(e)}。若是 policy_approval_required，请先在策略区批准 config:write`, "err");
    }
  });
}

async function testWebhook(overrideUrl) {
  if (!canWrite()) { toast("请先获取 GUI 控制权", "err"); return null; }
  let res = null;
  await runExclusiveOp("auto-test-webhook", async () => {
    try {
      const payload = overrideUrl && String(overrideUrl).trim() ? { webhook_url: String(overrideUrl).trim() } : {};
      res = await rpc("automation.test_webhook", payload);
      toast("测试战报 Webhook 已发送（2xx）", "ok");
      await pollCoreNow();
    } catch (e) {
      toast(`测试战报发送失败：${errText(e)}`, "err");
    }
  });
  return res;
}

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

// ------------------------------------------------------------------ ingest / polling
function ingestTraces(list) {
  let changed = false;
  let latestTrace = null;
  for (const t of list) {
    if (!t || t.seq == null || state.seenTraces.has(t.seq)) continue;
    state.seenTraces.add(t.seq);
    state.traces.push(t);
    if (!latestTrace || t.seq > latestTrace.seq) latestTrace = t;
    changed = true;
  }
  if (!changed) return;
  state.traces.sort((a, b) => a.seq - b.seq);
  if (state.traces.length > MAX_TRACES) {
    const drop = state.traces.splice(0, state.traces.length - MAX_TRACES);
    for (const t of drop) state.seenTraces.delete(t.seq);
  }
  renderTraces();
  if (latestTrace) window.MaaDailyUI?.onTraceIngested?.(latestTrace);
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
    status: null, tasks: [], runs: [], traces: [],
    historyTraces: { runId: null, items: [] }, traceQueryRequest: 0,
    surfaceHint: "", logs: [], events: [], maxLogSeq: 0,
    seenLogs: new Set(), seenTraces: new Set(), seenEvents: new Set(),
    selectedTraceSeq: null, followRunId: null, traceClearedSeq: 0, logsClearedSeq: 0,
    hiddenTaskIds: new Set(), lastEvent: null, config: null, diag: null,
    settingsMsg: { kind: "", text: "" }, automationDirty: false, lastPolicyAuditSig: null,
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
      if (st.automation?.config) state.automation = { ...st.automation.config, last_result: st.automation.last_result, next_run: st.automation.next_run, next_shift: st.automation.next_shift, next_infrast: st.automation.next_infrast, upcoming: st.automation.upcoming, last_webhook: st.automation.last_webhook, local_timezone: st.automation.local_timezone };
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

// ------------------------------------------------------------------ UI mode & bindings
function syncProviderFields() {
  const provider = $("conn-provider")?.value || "adb";
  const isPc = provider === "pc_window";
  if ($("adb-fields")) $("adb-fields").hidden = isPc;
  if ($("pc-window-fields")) $("pc-window-fields").hidden = !isPc;
}

function applyUiMode(mode, opts = {}) {
  const normalized = mode === "debug" || mode === "pro" ? "debug" : "daily";
  const isDaily = normalized === "daily";
  const prevMode = document.body.dataset.uiMode || "";
  const stage = $("prts-stage");
  const dailyHome = $("daily-home");
  const debugWorkspace = $("debug-workspace");
  const immediate = !!opts.immediate || !prevMode || prevMode === normalized || !stage || !dailyHome || !debugWorkspace || prefersReducedMotion();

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
  try { localStorage.setItem("maa.uiMode", normalized); } catch (_) { /* ignore storage failure */ }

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
  const outSnap = isDaily ? window.MaaDebugUI?.getDepthState?.() : window.MaaDailyUI?.getDepthState?.();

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

function saveInputs() {
  try {
    localStorage.setItem("maa.connProvider", $("conn-provider")?.value || "adb");
    localStorage.setItem("maa.adbPath", $("adb-path").value.trim());
    localStorage.setItem("maa.serial", $("serial").value.trim());
    localStorage.setItem("maa.touchMode", $("touch-mode").value);
    localStorage.setItem("maa.pcWindowTarget", $("pc-window-target")?.value.trim() || "");
    localStorage.setItem("maa.pcInputMode", $("pc-input-mode")?.value || "foreground");
    localStorage.setItem("maa.logKeep", String(state.logKeep));
    localStorage.setItem("maa.logLevel", state.logLevel);
  } catch (_) { /* ignore storage failure */ }
}

function initInputs() {
  const get = (k, d) => { try { return localStorage.getItem(k) || d; } catch (_) { return d; } };
  $("btn-sfx-toggle")?.setAttribute("aria-pressed", window.MaaSfx?.isEnabled?.() ? "true" : "false");
  applyUiMode(get("maa.uiMode", "daily"), { immediate: true });
  if ($("conn-provider")) $("conn-provider").value = get("maa.connProvider", "adb");
  $("adb-path").value = get("maa.adbPath", "D:\\MuMuPlayer\\nx_main\\adb.exe");
  $("serial").value = get("maa.serial", "127.0.0.1:16384");
  $("touch-mode").value = get("maa.touchMode", "auto");
  if ($("pc-window-target")) $("pc-window-target").value = get("maa.pcWindowTarget", "");
  if ($("pc-input-mode")) $("pc-input-mode").value = get("maa.pcInputMode", "foreground");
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
    if (!isArmed("release")) { arm("release"); updateButtons(); return; }
    state.armed = null;
    action("control.release", {}, () => { state.epoch = null; toast("已停止、清空待执行并释放控制权", "ok"); });
  });
  $("take-control").addEventListener("click", () => takeControl());
  $("btn-coop-grant")?.addEventListener("click", () => {
    action("control.coop_grant", { grantee: "ai", allowed_caps: ["input:tap", "input:swipe"], max_actions: 1, ttl_seconds: 300 }, () =>
      toast("已授权 AI 一次安全直写（5 分钟内有效，控制权变更/撤销/kill switch 立即失效）", "ok"),
    );
  });
  $("btn-coop-revoke")?.addEventListener("click", () => {
    void runExclusiveOp("coop-revoke", async () => {
      try { await rpc("control.coop_revoke", {}); toast("已撤销 AI 协作授权", "ok"); }
      catch (e) { toast(`撤销协作授权失败：${errText(e)}`, "err"); }
      await pollCoreNow();
    });
  });
  $("btn-kill-switch").addEventListener("click", () => {
    // Two clicks, but deliberately no lease: anyone at the keyboard can pull the plug.
    if (!isArmed("kill")) { arm("kill"); updateButtons(); return; }
    state.armed = null;
    void runExclusiveOp("kill-switch", async () => {
      try {
        const r = await rpc("control.kill_switch", {});
        toast(`已关闭直写${r?.run_stopped ? "，已停止 AI 任务" : ""}${r?.ai_lease_revoked ? "，已撤销 AI 租约" : ""}`, "ok");
      } catch (e) { toast(`kill switch 失败：${errText(e)}`, "err"); }
      await pollCoreNow();
    });
  });
  $("error-dismiss").addEventListener("click", () => { state.pageError = ""; renderError(); });
  $("btn-start-daemon")?.addEventListener("click", () => void startDaemon(false));
  $("refresh").addEventListener("click", () => {
    void runExclusiveOp("refresh", async () => {
      state.pageError = "";
      await pollDaemon(true);
      await pollCoreNow();
      $("refresh").title = `最近刷新 ${new Date().toLocaleTimeString("zh-CN", { hour12: false })}`;
    });
  });
  $("conn-provider")?.addEventListener("change", () => { state.surfaceHint = ""; syncProviderFields(); saveInputs(); renderCore(); });
  $("btn-refresh-windows")?.addEventListener("click", () => {
    if ($("btn-refresh-windows").disabled) return;
    void runExclusiveOp("refresh-windows", async () => {
      try {
        populateWindowPicker(await rpc("core.discover_surfaces", { provider: "pc_window" }));
      } catch (e) { toast(`枚举窗口失败：${errText(e)}`, "err"); }
    });
  });
  $("pc-window-picker")?.addEventListener("change", () => {
    const val = $("pc-window-picker").value;
    if (val && $("pc-window-target")) { $("pc-window-target").value = val; saveInputs(); }
  });
  $("btn-connect").addEventListener("click", () => {
    saveInputs();
    const provider = $("conn-provider")?.value || "adb";
    let params;
    if (provider === "pc_window") {
      const target = $("pc-window-target")?.value.trim() || "";
      if (!target) { toast("请输入目标窗口标题或 hwnd:0x...", "err"); return; }
      params = { provider: "pc_window", address: target, input_mode: $("pc-input-mode")?.value || "foreground" };
    } else {
      params = { provider: "adb", adb_path: $("adb-path").value.trim(), serial: $("serial").value.trim(), touch_mode: $("touch-mode").value };
    }
    action("core.connect", params, async () => {
      state.surfaceHint = "";
      toast(provider === "pc_window" ? "PC 窗口已连接" : "设备已连接", "ok");
      await pollDaemon(false);
      await loadCoreAll();
      await loadConfig(true);
    });
  });
  $("btn-disconnect").addEventListener("click", () => action("core.disconnect", {}, () => { state.surfaceHint = ""; }));
  $("btn-probe")?.addEventListener("click", () => {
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
      } catch (e) { toast(`自检失败：${errText(e)}`, "err"); }
    });
  });
  $("btn-bench")?.addEventListener("click", () => {
    if ($("btn-bench").disabled) return;
    void runExclusiveOp("bench", async () => {
      try {
        const r = await rpc("core.probe_surface", { bench_frames: 15 });
        const warnings = Array.isArray(r?.warnings) ? r.warnings : [];
        if (r?.supported === false) { toast(`当前为 ${r.provider || "adb"} 模式，不支持 PC 抓帧测速`, "warn"); return; }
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
      } catch (e) { toast(`抓帧测速失败：${errText(e)}`, "err"); }
    });
  });
  $("btn-blackbox")?.addEventListener("click", () => {
    if ($("btn-blackbox").disabled) return;
    void runExclusiveOp("blackbox", async () => {
      try {
        const r = await rpc("core.dump_blackbox", { reason: "desktop_manual" });
        toast(`已导出黑盒关键帧（${r?.keyframes_written ?? 0} 帧）：${r?.manifest_file || "blackbox"}`, "ok");
      } catch (e) { toast(`黑盒导出失败：${errText(e)}`, "err"); }
    });
  });
  $("btn-add-selected").addEventListener("click", () => addSelectedTasks());
  $("btn-enqueue-daily-recommended")?.addEventListener("click", () => void enqueueRecommendedDaily());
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
  $("daily-run-config")?.addEventListener("change", (e) => {
    if (e.target.closest("input.daily-step-check")) renderPcTaskConfig();
  });
  $("btn-sfx-toggle")?.addEventListener("click", () => {
    const next = !window.MaaSfx?.isEnabled?.();
    window.MaaSfx?.setEnabled?.(next);
    if (next) window.MaaSfx?.playSwitch?.();
    toast(next ? "已开启终端机械微音效" : "已静音终端微音效", "ok");
  });
  $("ui-mode-switch")?.addEventListener("click", (e) => {
    const btn = e.target.closest("button[data-ui-mode]");
    if (!btn || document.body.dataset.uiMode === btn.dataset.uiMode) return;
    const next = btn.dataset.uiMode;
    applyUiMode(next);
    toast(next === "daily" ? "已切换至「日常主页」" : "已切换至「调试运维」控制台", "ok");
  });
  $("btn-preset-readonly")?.addEventListener("click", () => {
    if (selectTaskPreset(["SanityInspect", "AwardInspect", "InfrastInspect"], false)) toast("已勾选只读体检组合（点击「添加所选任务」加入队列）", "ok");
  });
  $("btn-preset-safe-daily")?.addEventListener("click", () => {
    if (selectTaskPreset(["DailyRun"], true)) toast("已勾选保守日常编排（非消耗项开启；请核对后点击「添加所选任务」）", "ok");
  });
  $("btn-preset-fight")?.addEventListener("click", () => {
    if (selectTaskPreset(["GenericFight"], false)) toast("已勾选 GenericFight，请确认关卡代号与次数后添加", "ok");
  });
  $("btn-refresh-queue").addEventListener("click", () => pollCoreNow());
  $("btn-start").addEventListener("click", () => action("task.start", {}, (r) => { if (r?.run_id) onNewRun(r.run_id); }));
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
  $("btn-config-reset").addEventListener("click", () => { populateConfigForm(state.config); state.settingsMsg = { kind: "", text: "" }; renderSettings(); });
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
  $("auto-test-webhook")?.addEventListener("click", () => void testWebhook($("auto-webhook")?.value));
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
      if (actBtn.dataset.rowAct === "preview" && t.frame_id) void window.MaaDailyUI?.previewFrameById?.(t.frame_id, `TRACE #${t.seq} · ${t.node || ""}`, t);
      else if (actBtn.dataset.rowAct === "copy") void copyText(JSON.stringify(t, null, 2), " NodeTrace JSON");
      return;
    }
    const tr = e.target.closest("tr[data-seq]");
    if (tr) selectTraceBySeq(Number(tr.dataset.seq));
  });
  $("trace-view").addEventListener("change", (e) => {
    state.traceView = e.target.value;
    const rid = viewRunId();
    const isExplicitRun = state.traceView !== "current" && state.traceView !== "all";
    if (!isExplicitRun) state.historyTraces = { runId: null, items: [] };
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
      if (rid) { state.traceView = rid; renderTraceViewSelect(); }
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
  $("btn-preview-trace-frame")?.addEventListener("click", (e) => {
    e.preventDefault();
    const t = findTraceBySeq(state.selectedTraceSeq);
    if (t?.frame_id) void window.MaaDailyUI?.previewFrameById?.(t.frame_id, `TRACE #${t.seq} · ${t.node || ""}`, t);
  });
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
  $("log-search").addEventListener("input", (e) => { state.logQuery = e.target.value.trim(); renderLogs(); renderEvents(); });
  $("log-level").addEventListener("change", (e) => { state.logLevel = e.target.value; saveInputs(); renderLogs(); });
  $("log-keep").addEventListener("change", (e) => { state.logKeep = Number(e.target.value) || 500; saveInputs(); trimLogs(); renderLogs(); });
  $("log-pause").addEventListener("change", (e) => {
    state.logPaused = e.target.checked;
    if (!state.logPaused) { renderLogs(); renderEvents(); }
  });
  $("log-copy").addEventListener("click", () => {
    if (state.tab === "logs") copyText(visibleLogs().map((r) => `${r.ts} #${r.seq} [${r.level}] ${r.target} ${r.message}`).join("\n"), `日志（${visibleLogs().length} 行）`);
    else copyText(visibleEvents().map((ev) => JSON.stringify(ev)).join("\n"), `事件 JSONL（${visibleEvents().length} 行）`);
  });
  $("log-clear").addEventListener("click", () => {
    if (state.tab === "logs") { state.logsClearedSeq = state.maxLogSeq; renderLogs(); }
    else { state.events = []; state.seenEvents.clear(); renderEvents(); }
  });
}

function openTraceForRun(runId) {
  applyUiMode("debug");
  if (!runId) { renderTraces(); return; }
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

async function setCloseToTray(enabled) {
  const next = !!enabled;
  try { localStorage.setItem("maa.closeToTray", next ? "1" : "0"); } catch (_) { /* ignore storage failure */ }
  if (!invoke) return { ok: false, fallback: true, enabled: next };
  try {
    await invoke("set_close_to_tray", { enabled: next });
    return { ok: true, enabled: next };
  } catch (e) {
    console.warn("set_close_to_tray failed", e);
    return { ok: false, error: String(e?.message ?? e), enabled: next };
  }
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
  saveAutomation,
  testWebhook,
  setCloseToTray,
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
