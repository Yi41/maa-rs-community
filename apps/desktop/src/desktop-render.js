// maa-rs desktop console render & view helpers.
// Pure classic global-scope script (loaded after desktop-state.js and before main.js).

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
      if (s) {
        $("auto-time").value = s.time_local || s.time_utc || "08:00";
        $("auto-task").value = s.task_type || "StartUp";
      }
    }
    const nextShiftText = a.next_shift?.trigger_time
      ? ` · 下次换班=${a.next_shift.trigger_time}(${a.next_shift.timezone})`
      : a.next_run?.trigger_time
        ? ` · 下次=${a.next_run.trigger_time}(${a.next_run.timezone})`
        : "";
    const whText = a.last_webhook
      ? ` · webhook=${a.last_webhook.ok ? "OK" : "ERR"}`
      : "";
    $("automation-status").textContent = `reconnect=${!!a.reconnect_enabled} notify=${!!a.notifications_enabled} schedules=${(a.schedules || []).filter((s) => s.enabled).length}${nextShiftText}${whText} · ${a.last_result || "未执行"}`;
  }
  $("diagnosis-export-result").textContent = state.diagnosisExport;
  window.MaaDailyUI?.sync?.();
  window.MaaDebugUI?.sync?.();
}

// ------------------------------------------------------------------ diagnosis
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

// ------------------------------------------------------------------ settings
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

// ------------------------------------------------------------------ UI transition & picker view helpers
const UI_TX_STAGGER_MS = 370;
let uiTxTimer = 0;
let uiTxGen = 0;
let uiGaugeTimer = 0;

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

function populateWindowPicker(r) {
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
  const targetInput = $("pc-window-target");
  const curTarget = (targetInput?.value || "").trim().toLowerCase();
  const curStillValid = !!curTarget && targets.some((t) =>
    [t.address, t.surface_id, t.label].some((v) => String(v || "").trim().toLowerCase() === curTarget),
  );
  const gameTarget = targets.find((t) => /明日方舟|Arknights/i.test(String(t.label || "")));
  if (!curStillValid && gameTarget) {
    const pickAddr = gameTarget.address || gameTarget.surface_id || "";
    if (pickAddr) {
      picker.value = pickAddr;
      if (targetInput) targetInput.value = pickAddr;
      saveInputs();
      toast(`已发现 ${targets.length} 个窗口，已自动选中：${gameTarget.label || gameTarget.surface_id} (${pickAddr})`, "ok");
    } else {
      toast(`已发现 ${targets.length} 个可见窗口`, "ok");
    }
  } else {
    toast(`已发现 ${targets.length} 个可见窗口`, "ok");
  }
  window.MaaDailyUI?.sync?.();
}
