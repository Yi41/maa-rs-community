// maa-desktop — Unattended butler drawer, local schedule drafts, TTL grant decay & post-op debrief.
// Pure classic IIFE exposing window.MaaDailyButler (zero leaked globals).
(function () {
  "use strict";

  const $ = (id) => document.getElementById(id);
  const DAILY_AUTO_IDS = [
    "daily-auto-reconnect",
    "daily-auto-notify",
    "daily-auto-webhook",
  ];

  let ctx = {
    getBridge: () => null,
    esc: (v) => String(v ?? ""),
    getTasks: () => [],
    loadBoolPref: (_k, d) => d,
    saveBoolPref: () => {},
    isReducedMotion: () => false,
    isFocused: () => true,
    isHidden: () => false,
  };

  let dailyAutoDirty = false;
  let dailyScheduleDraft = [];
  let countdownTimer = null;

  // TTL decay & extinguish state
  const grantCache = new Map(); // id -> { grant, initialCount, totalTtlMs }
  const extinguishingGrants = new Map(); // id -> { grant, initialCount, totalTtlMs, until }
  let grantDecayTimer = null;
  let fixtureGrants = null; // null | { grants, remainingMap }

  // Debrief & activity state
  let currentDebrief = null;
  let lastStandaloneDebriefKey = null;
  const runStartTimes = new Map();
  let lastActivitySig = "";

  function esc(v) {
    return ctx.esc(v);
  }

  function init(nextCtx) {
    if (nextCtx && typeof nextCtx === "object") {
      ctx = { ...ctx, ...nextCtx };
    }
  }

  // ---------------------------------------------------------------- TTL decay & extinguish safety gates
  function formatCountdown(ms) {
    const total = Math.max(0, Math.ceil(ms / 1000));
    const m = String(Math.floor(total / 60)).padStart(2, "0");
    const s = String(total % 60).padStart(2, "0");
    return `${m}:${s}`;
  }

  function syncGrantDecayTimer() {
    const bridge = ctx.getBridge();
    const src = fixtureGrants ? fixtureGrants.grants : (bridge?.state?.status?.policy?.grants || []).filter((g) => !g.revoked);
    const hasTtl = src.some((g) => !!g.expires_at);
    const hasExtinguish = extinguishingGrants.size > 0;
    const need = (hasTtl || hasExtinguish) && ctx.isFocused() && !ctx.isHidden();
    if (need && !grantDecayTimer) {
      grantDecayTimer = setInterval(() => renderGrantsOnly(), 1000);
    } else if (!need && grantDecayTimer) {
      clearInterval(grantDecayTimer);
      grantDecayTimer = null;
    }
  }

  function renderGrantsOnly() {
    const bridge = ctx.getBridge();
    const grantsEl = $("daily-active-grants");
    const revokeAllBtn = $("daily-btn-revoke-all");
    if (!grantsEl) return;

    const liveGrants = fixtureGrants
      ? fixtureGrants.grants
      : (bridge?.state?.status?.policy?.grants || []).filter((g) => !g.revoked);
    const remainingMap = fixtureGrants
      ? fixtureGrants.remainingMap
      : (bridge?.state?.status?.policy?.remaining || {});
    const canRevoke = fixtureGrants ? true : !!bridge?.canWrite?.();
    const now = Date.now();

    const activeIds = new Set();
    for (const g of liveGrants) {
      activeIds.add(g.id);
      if (extinguishingGrants.has(g.id)) extinguishingGrants.delete(g.id);
      if (!grantCache.has(g.id)) {
        const createdMs = g.created_at ? Date.parse(g.created_at) : NaN;
        const expiresMs = g.expires_at ? Date.parse(g.expires_at) : NaN;
        const totalTtlMs = Number.isFinite(createdMs) && Number.isFinite(expiresMs) && expiresMs > createdMs
          ? expiresMs - createdMs
          : 600000;
        const remC = remainingMap[g.id]?.count;
        const initialCount = g.budget?.count ?? (typeof remC === "number" ? remC : 0);
        grantCache.set(g.id, { grant: g, initialCount, totalTtlMs });
      } else {
        grantCache.get(g.id).grant = g;
      }
    }

    for (const [id, entry] of [...grantCache.entries()]) {
      if (!activeIds.has(id)) {
        grantCache.delete(id);
        extinguishingGrants.set(id, { ...entry, until: now + 650 });
      }
    }
    for (const [id, entry] of [...extinguishingGrants.entries()]) {
      if (now >= entry.until) extinguishingGrants.delete(id);
    }

    if (revokeAllBtn) {
      revokeAllBtn.hidden = liveGrants.length === 0 || !canRevoke;
    }

    const rows = [];
    for (const g of liveGrants.slice(0, 6)) {
      const meta = grantCache.get(g.id) || { initialCount: g.budget?.count || 0, totalTtlMs: 600000 };
      const remCount = remainingMap[g.id]?.count;
      const countText = remCount != null
        ? meta.initialCount > 0 ? `剩 ${remCount}/${meta.initialCount} 次` : `剩 ${remCount} 次`
        : "不限次";
      let ttlText = g.scope === "session" ? "本次会话" : g.scope || "once";
      let ttlRatio = 1;
      let isCritical = false;
      if (g.expires_at) {
        const expMs = Date.parse(g.expires_at);
        if (Number.isFinite(expMs)) {
          const remMs = Math.max(0, expMs - now);
          ttlText = formatCountdown(remMs);
          ttlRatio = meta.totalTtlMs > 0 ? Math.min(1, remMs / meta.totalTtlMs) : 0;
          if (remMs < 60000) isCritical = true;
        }
      }
      const countRatio = meta.initialCount > 0 && typeof remCount === "number"
        ? Math.max(0, Math.min(1, remCount / meta.initialCount))
        : 1;
      if (meta.initialCount > 0 && typeof remCount === "number" && countRatio < 0.15) isCritical = true;
      const ratio = Math.max(0, Math.min(1, Math.min(ttlRatio, countRatio)));

      rows.push(`<li class="prts-grant-item${isCritical ? " is-critical" : ""}">
        <div class="prts-grant-top">
          <div class="prts-grant-info">
            <span class="prts-mono">${esc(g.capability)}</span>
            <span class="prts-grant-meta">· ${esc(ttlText)} · ${esc(countText)}</span>
          </div>
          <button type="button" class="prts-btn-ghost" data-daily-revoke="${esc(g.id)}" ${canRevoke ? "" : "disabled"}>撤销</button>
        </div>
        <div class="prts-decay-track" aria-hidden="true">
          <div class="prts-decay-fill" style="transform:scaleX(${ratio.toFixed(3)})"></div>
        </div>
      </li>`);
    }

    for (const [id, entry] of extinguishingGrants.entries()) {
      rows.push(`<li class="prts-grant-item is-extinguished" data-ext="${esc(id)}">
        <div class="prts-grant-top">
          <div class="prts-grant-info">
            <span class="prts-mono">${esc(entry.grant.capability)}</span>
            <span class="prts-grant-meta">· 已撤销 · 00:00</span>
          </div>
          <span class="prts-dim">归零</span>
        </div>
        <div class="prts-decay-track" aria-hidden="true">
          <div class="prts-decay-fill" style="transform:scaleX(0)"></div>
        </div>
      </li>`);
    }

    grantsEl.innerHTML = rows.length ? rows.join("") : `<li class="prts-empty-note">当前无活动临时授权</li>`;
    syncGrantDecayTimer();
  }

  function setGrantsFixture(grants, remainingMap) {
    if (!grants) {
      fixtureGrants = null;
      grantCache.clear();
      extinguishingGrants.clear();
    } else {
      fixtureGrants = { grants, remainingMap: remainingMap || {} };
    }
    renderGrantsOnly();
  }

  // ---------------------------------------------------------------- Rhine dossier post-op debrief card
  function showDebrief(data) {
    const bridge = ctx.getBridge();
    const card = $("daily-debrief-card");
    if (!card || !data) return;
    currentDebrief = data;
    const status = data.status || "completed";
    const isOk = status === "completed";
    const isWarn = status === "stopped" || status === "aborted";
    card.className = `prts-debrief${isWarn ? " is-warn" : !isOk ? " is-error" : ""} is-entering`;
    card.hidden = false;

    const done = data.completed ?? 0;
    const total = data.total ?? 0;
    const ratioVal = total > 0 ? Math.max(0, Math.min(1, done / total)) : (isOk ? 1 : 0);
    if ($("daily-debrief-stamp")) {
      $("daily-debrief-stamp").textContent = isOk ? "OP COMPLETE" : isWarn ? "OP HALTED" : "OP FAILED";
    }
    if ($("daily-debrief-ratio")) {
      $("daily-debrief-ratio").textContent = `${done} / ${total}`;
    }
    if ($("daily-debrief-meter-fill")) {
      $("daily-debrief-meter-fill").style.transform = `scaleX(${ratioVal.toFixed(3)})`;
    }

    const elapsedText = typeof data.elapsedMs === "number" && data.elapsedMs >= 0
      ? `${(data.elapsedMs / 1000).toFixed(1)}s`
      : "—";
    if ($("daily-debrief-elapsed")) $("daily-debrief-elapsed").textContent = elapsedText;

    let sanityText = "—";
    if (data.preSanity != null && data.postSanity != null) {
      const diff = Number(data.postSanity) - Number(data.preSanity);
      const diffStr = Number.isFinite(diff) ? (diff > 0 ? ` (+${diff})` : ` (${diff})`) : "";
      sanityText = `${data.preSanity} → ${data.postSanity}${diffStr}`;
    } else if (data.postSanity != null) {
      sanityText = `${data.postSanity}`;
    }
    if ($("daily-debrief-sanity")) $("daily-debrief-sanity").textContent = sanityText;

    let grantText = "无临时授权";
    if ((data.issuedGrants ?? 0) > 0) {
      grantText = data.revokedGrants === data.issuedGrants
        ? `已撤销 (${data.revokedGrants}/${data.issuedGrants})`
        : `保留 (${data.revokedGrants ?? 0}/${data.issuedGrants})`;
    } else if (data.grantLabel) {
      grantText = data.grantLabel;
    }
    if ($("daily-debrief-grants")) $("daily-debrief-grants").textContent = grantText;

    const rid = data.lastRunId || "—";
    const shortId = bridge?.shortRun ? bridge.shortRun(rid) : (rid.length > 14 ? `…${rid.slice(-10)}` : rid);
    if ($("daily-debrief-runid")) $("daily-debrief-runid").textContent = `RUN // ${shortId}`;
    const bc = $("daily-debrief-barcode");
    if (bc) bc.innerHTML = window.MaaOrbitEngine.buildSplashBarcodeSvg(`DEBRIEF-${rid}`);

    const noteEl = $("daily-debrief-note");
    if (noteEl) {
      noteEl.textContent = data.note || "";
      noteEl.hidden = !data.note;
    }
    if ($("daily-debrief-trace")) {
      $("daily-debrief-trace").disabled = !data.lastRunId && !bridge?.state?.traces?.length;
    }

    requestAnimationFrame(() => {
      card.classList.remove("is-entering");
    });
  }

  function dismissDebrief() {
    const card = $("daily-debrief-card");
    if (card) card.hidden = true;
    currentDebrief = null;
  }

  function showDebriefFixture(data) {
    showDebrief(data);
    const card = $("daily-debrief-card");
    if (card) card.classList.remove("is-entering");
  }

  function checkStandaloneDebrief() {
    const bridge = ctx.getBridge();
    if (!bridge || window.MaaDailyPreflight?.isSessionActive?.()) return;
    const events = bridge.state.events || [];
    for (let i = events.length - 1; i >= 0; i--) {
      const ev = events[i];
      if (ev.kind !== "run.finished") continue;
      const key = `${ev.kind}:${ev.seq}`;
      if (key === lastStandaloneDebriefKey) return;
      if (lastStandaloneDebriefKey === null) {
        // Seed on initial load so historical events do not pop a debrief unprompted.
        lastStandaloneDebriefKey = key;
        return;
      }
      lastStandaloneDebriefKey = key;
      const d = ev.data || {};
      const runId = ev.run_id || d.run_id || null;
      const sanity = extractLatestSanity();
      const activeGrants = (bridge.state.status?.policy?.grants || []).filter((g) => !g.revoked).length;
      showDebrief({
        status: d.status || "completed",
        completed: d.status === "completed" ? 1 : 0,
        total: 1,
        elapsedMs: null,
        preSanity: null,
        postSanity: sanity ? sanity.current : null,
        issuedGrants: 0,
        revokedGrants: 0,
        grantLabel: activeGrants > 0 ? `仍有 ${activeGrants} 项活跃` : "当前无临时授权",
        lastRunId: runId,
        note: d.task_type ? `单次运行：${d.task_type}${d.failed_reason_code ? ` · ${d.failed_reason_code}` : ""}` : "",
      });
      return;
    }
  }

  // ---------------------------------------------------------------- run telemetry / sanity helpers
  function extractLatestSanity() {
    const bridge = ctx.getBridge();
    const pools = [...(bridge?.state?.traces || [])];
    if (bridge?.state?.historyTraces?.items?.length) {
      pools.push(...bridge.state.historyTraces.items);
    }
    pools.sort((a, b) => (a.seq || 0) - (b.seq || 0));
    for (let i = pools.length - 1; i >= 0; i--) {
      const t = pools[i];
      if (!t || t.node !== "SanityOcr") continue;
      const reason = String(t.decision?.reason || "");
      const m = reason.match(/(\d+)\s*\/\s*(\d+)/);
      if (m) return { current: m[1], max: m[2] };
      const texts = (t.observation?.candidates || []).map((c) => c?.text || "").join(" ");
      const m2 = texts.match(/(\d+)\s*\/\s*(\d+)/);
      if (m2) return { current: m2[1], max: m2[2] };
      const ocrText = String(t.observation?.result?.ocr?.text || "");
      const m3 = ocrText.match(/(\d+)\s*\/\s*(\d+)/);
      if (m3) return { current: m3[1], max: m3[2] };
    }
    return null;
  }

  function getRunStartMs(runId) {
    const bridge = ctx.getBridge();
    if (!runId) return Date.now();
    if (runStartTimes.has(runId)) return runStartTimes.get(runId);
    const activeSession = window.MaaDailyPreflight?.getActiveSession?.();
    if (activeSession?.activeRunId === runId && activeSession.startedAt) {
      runStartTimes.set(runId, activeSession.startedAt);
      return activeSession.startedAt;
    }
    const evs = bridge?.state?.events || [];
    for (let i = evs.length - 1; i >= 0; i--) {
      const ev = evs[i];
      if ((ev.kind === "run.started" || ev.kind === "task.started") && (ev.run_id === runId || ev.data?.run_id === runId)) {
        const parsed = ev.ts ? Date.parse(ev.ts) : NaN;
        if (Number.isFinite(parsed)) {
          runStartTimes.set(runId, parsed);
          return parsed;
        }
      }
    }
    const now = Date.now();
    runStartTimes.set(runId, now);
    return now;
  }

  function findLatestTraceForRun(runId) {
    const bridge = ctx.getBridge();
    if (!runId || !bridge) return null;
    const traces = bridge.state.traces || [];
    for (let i = traces.length - 1; i >= 0; i--) {
      if (traces[i]?.run_id === runId) return traces[i];
    }
    const hist = bridge.state.historyTraces;
    if (hist?.runId === runId && Array.isArray(hist.items)) {
      for (let i = hist.items.length - 1; i >= 0; i--) {
        if (hist.items[i]) return hist.items[i];
      }
    }
    return null;
  }

  function findLatestFinishedInfoForType(taskType) {
    const bridge = ctx.getBridge();
    if (!bridge) return null;
    const tasks = bridge.state.tasks || [];
    for (let i = tasks.length - 1; i >= 0; i--) {
      const t = tasks[i];
      if (t?.task_type !== taskType) continue;
      if (["done", "completed", "failed", "error", "stopped"].includes(t.state)) {
        const isFail = t.state === "failed" || t.state === "error" || t.state === "stopped";
        let runId = t.run_id || null;
        if (!runId) {
          const runs = bridge.state.runs || [];
          const runMatch = runs.find((r) => t.task_id != null && r.task_id === t.task_id)
            || runs.find((r) => r.task_type === taskType);
          if (runMatch) runId = runMatch.run_id;
        }
        return { failed: isFail, runId, status: t.state };
      }
    }
    const evs = bridge.state.events || [];
    for (let i = evs.length - 1; i >= 0; i--) {
      const ev = evs[i];
      if (ev.kind !== "run.finished" && ev.kind !== "task.finished") continue;
      if ((ev.data?.task_type || "") !== taskType) continue;
      const st = ev.data?.status || "";
      return {
        failed: st !== "completed" && st !== "done",
        runId: ev.run_id || ev.data?.run_id || null,
        status: st || "done",
      };
    }
    const runs = bridge.state.runs || [];
    for (let i = 0; i < runs.length; i++) {
      const r = runs[i];
      if (r?.task_type !== taskType) continue;
      if (r.status && r.status !== "running") {
        return {
          failed: r.status !== "completed" && r.status !== "done",
          runId: r.run_id || null,
          status: r.status,
        };
      }
    }
    return null;
  }

  function syncTaskCardTelemetry() {
    const bridge = ctx.getBridge();
    if (!bridge) return;
    const st = bridge.state.status?.state || "unknown";
    const curRun = bridge.state.status?.current_run;
    const isRunningState = st === "running" || st === "paused";
    const pendingTasks = (bridge.state.tasks || []).filter((t) => t.state === "pending");

    for (const def of ctx.getTasks()) {
      const card = document.querySelector(`.prts-task-card[data-card-type="${def.type}"]`);
      const tel = document.querySelector(`.prts-task-telemetry[data-telemetry-for="${def.type}"]`);
      if (!card || !tel) continue;

      let mode = "none";
      let sig = "none";
      let html = "";

      if (isRunningState && curRun && curRun.task_type === def.type) {
        mode = "running";
        const latestTrace = findLatestTraceForRun(curRun.run_id);
        const nodeText = curRun.node || latestTrace?.node || "初始化…";
        const scoreVal = latestTrace?.observation?.result?.score;
        const scoreText = typeof scoreVal === "number" && Number.isFinite(scoreVal) ? scoreVal.toFixed(3) : "";
        const elapsedText = window.MaaDailyPreflight.formatElapsed(Date.now() - getRunStartMs(curRun.run_id));
        const runStateLabel = st === "paused" ? "已暂停" : "执行中";
        sig = `run|${st}|${curRun.run_id || ""}|${nodeText}|${scoreText}|${elapsedText}`;
        html = `<span class="prts-lamp ${st === "paused" ? "is-confirm" : "is-running"}" aria-hidden="true"></span>` +
          `<span class="prts-ttel-state">${esc(runStateLabel)}</span>` +
          `<span class="prts-ttel-meta prts-mono" title="${esc(nodeText)}">${esc(nodeText)}${scoreText ? ` · ${esc(scoreText)}` : ""} · ${esc(elapsedText)}</span>`;
      } else {
        const qIdx = pendingTasks.findIndex((t) => t.task_type === def.type);
        if (qIdx >= 0) {
          mode = "queued";
          const qCount = pendingTasks.filter((t) => t.task_type === def.type).length;
          sig = `q|${qIdx + 1}|${qCount}`;
          html = `<span class="prts-ttel-qbadge prts-mono">#${qIdx + 1}</span>` +
            `<span class="prts-ttel-meta">排队等待执行${qCount > 1 ? ` · 共 ${qCount} 项` : ""}</span>`;
        } else {
          const fin = findLatestFinishedInfoForType(def.type);
          if (fin) {
            mode = fin.failed ? "failed" : "done";
            const labelText = fin.failed ? (bridge.LABELS[fin.status] || "已失败") : "已完成";
            const btnText = fin.failed ? "查看失败 Trace" : "查看 Trace";
            sig = `fin|${mode}|${fin.status}|${fin.runId || ""}`;
            html = `<span class="prts-lamp ${fin.failed ? "is-error" : "is-idle"}" aria-hidden="true"></span>` +
              `<span class="prts-ttel-state ${fin.failed ? "prts-red-text" : "prts-dim"}">${esc(labelText)}</span>` +
              `<button type="button" class="prts-btn-ghost prts-ttel-jump${fin.failed ? " is-err" : ""}" data-jump-run="${esc(fin.runId || "")}">${esc(btnText)}</button>`;
          }
        }
      }

      card.classList.toggle("is-running-card", mode === "running");
      card.classList.toggle("is-queued-card", mode === "queued");
      card.classList.toggle("is-done-card", mode === "done");
      card.classList.toggle("is-failed-card", mode === "failed");

      if (mode === "none") {
        if (!tel.hidden) tel.hidden = true;
        if (tel.dataset.sig !== "none") { tel.dataset.sig = "none"; tel.innerHTML = ""; }
      } else {
        if (tel.hidden) tel.hidden = false;
        if (tel.dataset.sig !== sig) { tel.dataset.sig = sig; tel.innerHTML = html; }
      }
    }
  }

  function syncConnBar() {
    const bridge = ctx.getBridge();
    if (!bridge) return;
    const providerSel = $("daily-conn-provider");
    const targetInput = $("daily-conn-target");
    const picker = $("daily-conn-picker");
    const legacyProvider = $("conn-provider");
    const legacyPicker = $("pc-window-picker");
    const legacyPickerField = $("pc-window-picker-field");
    const isPc = (legacyProvider?.value || "adb") === "pc_window";

    if (providerSel && document.activeElement !== providerSel && legacyProvider) providerSel.value = legacyProvider.value;
    if (targetInput && document.activeElement !== targetInput) {
      targetInput.placeholder = isPc ? "明日方舟 或 hwnd:0x..." : "127.0.0.1:16384";
      targetInput.value = isPc ? ($("pc-window-target")?.value || "") : ($("serial")?.value || "");
    }
    if (picker && legacyPicker && legacyPickerField) {
      const showPicker = isPc && !legacyPickerField.hidden && legacyPicker.options.length > 0;
      picker.hidden = !showPicker;
      if (showPicker && document.activeElement !== picker) {
        const sig = Array.from(legacyPicker.options).map((o) => `${o.value}|${o.textContent}`).join("\n");
        if (picker.dataset.sig !== sig) { picker.innerHTML = legacyPicker.innerHTML; picker.dataset.sig = sig; }
        picker.value = legacyPicker.value;
      }
    }

    const st = bridge.state.status?.state || "unknown";
    const conn = bridge.state.status?.connection;
    const rawAddr = String(conn?.address || "");
    const dispAddr = rawAddr.replace(/^pc_window:/i, "");
    const lamp = $("daily-conn-lamp");
    const labelEl = $("daily-conn-state");
    const metaEl = $("daily-conn-meta");
    if (lamp && labelEl && metaEl) {
      let rawTitle = "";
      if (!bridge.state.daemon?.connected) {
        lamp.className = "prts-lamp is-error"; labelEl.textContent = "daemon 离线"; metaEl.textContent = "等待 maad…"; rawTitle = metaEl.textContent;
      } else if (st === "error" || conn?.state === "error") {
        lamp.className = "prts-lamp is-error"; labelEl.textContent = "连接异常"; metaEl.textContent = dispAddr || "请重新连接"; rawTitle = rawAddr || metaEl.textContent;
      } else if (st === "running" || st === "paused") {
        lamp.className = "prts-lamp is-running"; labelEl.textContent = st === "paused" ? "已暂停" : "运行中";
        const dev = conn?.device ? `${conn.device.width}×${conn.device.height}` : "";
        metaEl.textContent = [dispAddr, dev].filter(Boolean).join(" · ") || "—"; rawTitle = [rawAddr, dev].filter(Boolean).join(" · ") || "—";
      } else if (st === "connected") {
        lamp.className = "prts-lamp is-idle"; labelEl.textContent = "已连接";
        const dev = conn?.device ? `${conn.device.width}×${conn.device.height}` : "";
        metaEl.textContent = [dispAddr, dev].filter(Boolean).join(" · ") || "—"; rawTitle = [rawAddr, dev].filter(Boolean).join(" · ") || "—";
      } else {
        lamp.className = "prts-lamp is-idle"; labelEl.textContent = st === "connecting" ? "连接中" : "未连接";
        metaEl.textContent = "请刷新窗口或连接设备"; rawTitle = metaEl.textContent;
      }
      metaEl.title = rawTitle;
    }

    const focusNotice = $("daily-focus-notice");
    if (focusNotice) {
      const connProvider = conn?.provider || (isPc ? "pc_window" : "adb");
      const inputMode = String(conn?.input_mode || $("pc-input-mode")?.value || "");
      focusNotice.hidden = !(connProvider === "pc_window" && (inputMode.includes("foreground") || inputMode === "auto" || !conn));
    }

    const copyDisabled = (dstId, srcId) => { const dst = $(dstId); const src = $(srcId); if (dst && src) dst.disabled = src.disabled; };
    copyDisabled("daily-btn-refresh-win", "btn-refresh-windows");
    if ($("daily-btn-refresh-win")) $("daily-btn-refresh-win").hidden = !isPc;
    const daemonOk = !!bridge.state.daemon?.connected;
    const a = bridge.state.authority;
    const otherOwner = !bridge.canWrite() && !!a?.owner && a.owner !== "gui";
    const ownerLabel = otherOwner ? (bridge.OWNER_LABELS?.[a.owner] || a.owner) : "";
    const canAutoClaimGui = !bridge.canWrite() && (!a?.owner || a.owner === "gui") && !a?.closed;
    const connBtn = $("daily-btn-connect");
    if (connBtn) {
      const busyConn = ["connected", "connecting", "running", "paused"].includes(st);
      connBtn.disabled = !daemonOk || bridge.state.busy || otherOwner || !!a?.closed || busyConn;
      if (!daemonOk) connBtn.title = "等待 maad 守护进程上线";
      else if (otherOwner) connBtn.title = `控制权由 ${ownerLabel} 持有，请先在右下角「战况与授权」手动接管`;
      else if (a?.closed) connBtn.title = "daemon 正在关闭，无法连接";
      else if (busyConn) connBtn.title = st === "connected" ? "当前设备已连接" : "设备连接或任务运行中";
      else if (canAutoClaimGui) connBtn.title = "点击将先获取/接回 GUI 控制权并连接设备";
      else connBtn.title = "连接目标设备或 PC 窗口";
    }
    const discBtn = $("daily-btn-disconnect");
    if (discBtn) {
      discBtn.disabled = !daemonOk || bridge.state.busy || otherOwner || !!a?.closed || st === "idle" || st === "unknown";
      if (otherOwner) discBtn.title = `控制权由 ${ownerLabel} 持有，请先在右下角「战况与授权」手动接管`;
      else if (canAutoClaimGui && st !== "idle" && st !== "unknown") discBtn.title = "点击将先获取/接回 GUI 控制权并断开设备";
      else discBtn.title = "断开当前设备连接";
    }
    copyDisabled("daily-btn-probe", "btn-probe");
  }

  function syncStatusAndGrants() {
    const bridge = ctx.getBridge();
    if (!bridge) return;
    const sanity = extractLatestSanity();
    const sanityCurEl = $("daily-sanity-cur");
    if (sanityCurEl) {
      sanityCurEl.textContent = sanity ? sanity.current : "—";
      sanityCurEl.classList.toggle("is-empty", !sanity);
    }
    if ($("daily-sanity-max")) $("daily-sanity-max").textContent = sanity ? `/ ${sanity.max}` : "/ —";
    const sanityFill = $("daily-sanity-fill");
    if (sanityFill) {
      if (sanity && Number(sanity.max) > 0) {
        const pct = Math.max(0, Math.min(100, Math.round((Number(sanity.current) / Number(sanity.max)) * 100)));
        sanityFill.style.width = `${pct}%`;
      } else {
        sanityFill.style.width = "0%";
      }
    }

    const pending = bridge.state.tasks.filter((t) => t.state === "pending").length;
    const done = bridge.state.tasks.filter((t) => t.state === "done").length;
    if ($("daily-pending-count")) $("daily-pending-count").textContent = String(pending);
    if ($("daily-done-count")) $("daily-done-count").textContent = String(done);

    const a = bridge.state.authority;
    const leaseLamp = $("daily-lease-lamp");
    const leaseText = $("daily-lease-text");
    const leaseBtn = $("daily-btn-lease");
    const authBadge = $("daily-auth-badge");
    const legacyTake = $("take-control");
    const legacyRelease = $("release-control");

    if (bridge.canWrite()) {
      const runningNow = bridge.state.status?.state === "running";
      if (leaseLamp) leaseLamp.className = runningNow ? "prts-lamp is-running" : "prts-lamp is-idle";
      if (leaseText) leaseText.textContent = `GUI 已持锁 · epoch ${a?.epoch ?? "?"}`;
      if (authBadge) {
        authBadge.className = "prts-badge";
        authBadge.textContent = "可写";
      }
      if (leaseBtn) {
        leaseBtn.textContent = legacyRelease?.textContent || "释放控制权";
        leaseBtn.disabled = !!legacyRelease?.disabled;
        leaseBtn.dataset.mode = "release";
      }
    } else if (a?.owner === "gui") {
      if (leaseLamp) leaseLamp.className = "prts-lamp is-confirm";
      if (leaseText) leaseText.textContent = `已有 GUI 租约 · epoch ${a.epoch ?? "?"}`;
      if (authBadge) {
        authBadge.className = "prts-badge";
        authBadge.textContent = "只读";
      }
      if (leaseBtn) {
        leaseBtn.textContent = legacyTake?.textContent || "接回 GUI 租约";
        leaseBtn.disabled = !!legacyTake?.disabled;
        leaseBtn.dataset.mode = "take";
      }
    } else if (a?.owner && a.owner !== "gui") {
      if (leaseLamp) leaseLamp.className = "prts-lamp is-confirm";
      if (leaseText) leaseText.textContent = `由 ${bridge.OWNER_LABELS[a.owner] || a.owner} 持锁`;
      if (authBadge) {
        authBadge.className = "prts-badge is-risk";
        authBadge.textContent = "占用中";
      }
      if (leaseBtn) {
        leaseBtn.textContent = legacyTake?.textContent || "接管";
        leaseBtn.disabled = !!legacyTake?.disabled;
        leaseBtn.dataset.mode = "take";
      }
    } else {
      if (leaseLamp) leaseLamp.className = "prts-lamp is-idle";
      if (leaseText) leaseText.textContent = bridge.state.daemon?.connected ? "只读（无人持锁）" : "等待 daemon";
      if (authBadge) {
        authBadge.className = "prts-badge";
        authBadge.textContent = "只读";
      }
      if (leaseBtn) {
        leaseBtn.textContent = legacyTake?.textContent || "获取控制权";
        leaseBtn.disabled = !!legacyTake?.disabled;
        leaseBtn.dataset.mode = "take";
      }
    }

    renderGrantsOnly();

    const actEl = $("daily-activity-list");
    if (actEl) {
      const items = [...bridge.state.events]
        .filter((e) => ["run.started", "run.finished", "task.started", "task.finished", "connection.changed"].includes(e.kind))
        .slice(-5)
        .reverse();
      const actSig = items.map((ev) => `${ev.kind}:${ev.seq}:${ev.run_id || ev.data?.run_id || ""}:${ev.data?.status || ""}`).join("|");
      if (actSig !== lastActivitySig) {
        lastActivitySig = actSig;
        if (!items.length) {
          actEl.innerHTML = `<li class="prts-empty-note">暂无记录</li>`;
        } else {
          actEl.innerHTML = items.map((ev) => {
            const d = ev.data || {};
            const runId = ev.run_id || d.run_id || "";
            let text = ev.kind;
            if (ev.kind === "run.started" || ev.kind === "task.started") {
              text = `开始 ${d.task_type || "任务"}`;
            } else if (ev.kind === "run.finished" || ev.kind === "task.finished") {
              text = `结束：${bridge.LABELS[d.status] || d.status || "?"}${d.failed_reason_code ? ` (${d.failed_reason_code})` : ""}`;
            } else if (ev.kind === "connection.changed") {
              text = `设备 ${d.connected ? "已连接" : "已断开"}`;
            }
            if (ev.kind !== "connection.changed") {
              return `<li class="prts-activity-item">
                <button type="button" class="prts-activity-btn" data-activity-run="${esc(runId)}" title="${runId ? `跳转至 Trace (${esc(runId)})` : "无关联 run ID"}">
                  <span class="prts-activity-text">${esc(text)}</span>
                  <span class="prts-mono">${esc(bridge.fmtTime(ev.ts))}</span>
                </button>
              </li>`;
            }
            return `<li class="prts-activity-item">
              <span class="prts-activity-text" title="${esc(text)}">${esc(text)}</span>
              <span class="prts-mono">${esc(bridge.fmtTime(ev.ts))}</span>
            </li>`;
          }).join("");
        }
      }
    }
  }

  // ---------------------------------------------------------------- butler drawer & schedule drafts
  function dailyAutoFocused() {
    const active = document.activeElement;
    if (!active) return false;
    if (active.id && DAILY_AUTO_IDS.includes(active.id)) return true;
    return !!$("daily-auto-schedules")?.contains(active);
  }

  function formatCountdownHms(secs) {
    const s = Math.max(0, Math.floor(secs));
    const h = Math.floor(s / 3600);
    const m = Math.floor((s % 3600) / 60);
    const r = s % 60;
    return `${String(h).padStart(2, "0")}:${String(m).padStart(2, "0")}:${String(r).padStart(2, "0")}`;
  }

  function updateNextShiftBar() {
    const bridge = ctx.getBridge();
    const bar = $("daily-next-shift-bar");
    const labelEl = $("daily-next-shift-label");
    const cdEl = $("daily-next-shift-countdown");
    if (!bar || !labelEl || !cdEl || !bridge) return;
    const a = bridge.state.automation;
    const target = a?.next_infrast || a?.next_run || null;
    if (!target || !target.trigger_at) {
      bar.hidden = true;
      return;
    }
    const targetMs = Date.parse(target.trigger_at);
    const remSec = Number.isFinite(targetMs)
      ? Math.max(0, Math.round((targetMs - Date.now()) / 1000))
      : Math.max(0, Number(target.countdown_seconds) || 0);
    const tzText = target.timezone === "local" ? "本地" : "UTC";
    const shiftSuffix = target.shift_name ? ` · ${target.shift_name}` : "";
    const prefix = target.task_type === "InfrastShift" ? "下次换班" : "下次定时";
    labelEl.textContent = `${prefix}：${target.trigger_time || "--:--"} (${tzText}) · ${target.task_type}${shiftSuffix}`;
    cdEl.textContent = formatCountdownHms(remSec);
    bar.hidden = false;
  }

  function startCountdownTimer() {
    if (!countdownTimer) {
      countdownTimer = setInterval(updateNextShiftBar, 1000);
    }
  }

  function renderScheduleDraftRows() {
    const box = $("daily-auto-schedules");
    if (!box) return;
    if (!dailyScheduleDraft.length) {
      box.innerHTML = `<div class="prts-empty-note">暂无定时项；可点击「＋ 添加定时」或「按当前多班倒生成定时」。</div>`;
      return;
    }
    box.innerHTML = dailyScheduleDraft
      .map((s, idx) => `<div class="prts-auto-sched-item" data-sched-idx="${idx}">
        <input type="checkbox" class="prts-sched-enable" data-sched-field="enabled" ${s.enabled ? "checked" : ""} aria-label="启用定时 #${idx + 1}" />
        <input type="time" data-sched-field="time_local" value="${esc(s.time_local || s.time_utc || "08:00")}" aria-label="本地触发时间 #${idx + 1}" />
        <select data-sched-field="task_type" aria-label="定时任务类型 #${idx + 1}">
          <option value="InfrastShift"${s.task_type === "InfrastShift" ? " selected" : ""}>InfrastShift</option>
          <option value="InfrastCollect"${s.task_type === "InfrastCollect" ? " selected" : ""}>InfrastCollect</option>
          <option value="Award"${s.task_type === "Award" ? " selected" : ""}>Award</option>
          <option value="StartUp"${s.task_type === "StartUp" ? " selected" : ""}>StartUp</option>
        </select>
        ${s.task_type === "InfrastShift"
          ? `<label class="prts-auto-sched-attach" title="将当前已导入的排班/阈值/无人机参数随此定时任务保存"><input type="checkbox" data-sched-field="attach_params" ${s.attach_params ? "checked" : ""} /><span>附带排班</span></label>`
          : `<span class="prts-dim"></span>`}
        <button type="button" class="prts-btn-ghost" data-sched-del="${idx}" aria-label="删除定时 #${idx + 1}">×</button>
      </div>`)
      .join("");
  }

  function syncScheduleDraftFromAutomation(a) {
    const src = Array.isArray(a?.schedules) ? a.schedules : [];
    dailyScheduleDraft = src.slice(0, 8).map((s, idx) => ({
      id: s.id || `schedule-${idx}`,
      enabled: !!s.enabled,
      time_local: s.time_local || s.time_utc || "08:00",
      time_utc: s.time_utc || "00:00",
      task_type: s.task_type || "InfrastShift",
      params: s.params || null,
      attach_params: s.task_type === "InfrastShift" && !!(s.params && Object.keys(s.params).length),
      last_attempt_date: s.last_attempt_date || null,
      last_result: s.last_result || null,
    }));
  }

  function syncAutoDrawer() {
    const bridge = ctx.getBridge();
    if (!bridge) return;
    const a = bridge.state.automation;
    const trayOn = ctx.loadBoolPref("maa.closeToTray", false);
    const metaEl = $("daily-auto-summary-meta");
    const statusEl = $("daily-auto-status");
    const whEl = $("daily-auto-webhook-status");
    const saveBtn = $("daily-auto-save");
    const testWhBtn = $("daily-auto-test-webhook");
    const trayChk = $("daily-tray-close-min");

    if (trayChk && document.activeElement !== trayChk) {
      trayChk.checked = trayOn;
    }

    if (a && !dailyAutoDirty && !dailyAutoFocused()) {
      if ($("daily-auto-reconnect")) $("daily-auto-reconnect").checked = !!a.reconnect_enabled;
      if ($("daily-auto-notify")) $("daily-auto-notify").checked = !!a.notifications_enabled;
      if ($("daily-auto-webhook")) $("daily-auto-webhook").value = a.webhook_url || "";
      syncScheduleDraftFromAutomation(a);
      renderScheduleDraftRows();
    } else if (!a && !dailyAutoDirty && $("daily-auto-schedules") && !$("daily-auto-schedules").innerHTML) {
      renderScheduleDraftRows();
    }

    if (whEl) {
      const lw = a?.last_webhook;
      if (lw) {
        whEl.hidden = false;
        whEl.className = lw.ok ? "prts-empty-note prts-auto-status" : "prts-red-text prts-auto-status";
        whEl.textContent = `最近推送：${lw.ok ? "成功" : "失败"} · ${lw.event} · ${lw.detail} (${bridge.fmtTime ? bridge.fmtTime(lw.ts) : lw.ts})`;
      } else {
        whEl.hidden = true;
      }
    }

    if (metaEl) {
      if (dailyAutoDirty) {
        metaEl.textContent = "未保存";
      } else {
        const parts = [];
        const enCount = (a?.schedules || []).filter((s) => s.enabled).length;
        if (a?.reconnect_enabled) parts.push("自愈");
        if (a?.notifications_enabled) parts.push("通知");
        if (enCount > 0) parts.push(`定时 ${enCount}`);
        if (trayOn) parts.push("托盘");
        metaEl.textContent = parts.length ? parts.join(" · ") : "默认关闭";
      }
    }

    if (statusEl) {
      if (dailyAutoDirty) {
        statusEl.textContent = "有未保存修改；点击「保存配置」写入（仍需 config:write 授权）。";
      } else if (a) {
        const schedCount = (a.schedules || []).filter((s) => s.enabled).length;
        statusEl.textContent = `自愈=${a.reconnect_enabled ? "开" : "关"} · 通知=${a.notifications_enabled ? "开" : "关"} · 定时=${schedCount} · ${a.last_result || "未执行"}`;
      } else if (!bridge.state.daemon?.connected) {
        statusEl.textContent = "等待 maad 连接…";
      } else {
        statusEl.textContent = "默认关闭；保存仍受 config:write 策略门控。";
      }
    }

    const canSave = !(!bridge.state.daemon?.connected || !bridge.canWrite() || bridge.state.busy);
    if (saveBtn) saveBtn.disabled = !canSave;
    if (testWhBtn) testWhBtn.disabled = !canSave;
    updateNextShiftBar();
  }

  async function saveDailyAutomation() {
    const bridge = ctx.getBridge();
    if (!bridge?.canWrite?.()) {
      bridge?.toast?.("请先获取 GUI 控制权", "err");
      return;
    }
    const prev = bridge.state.automation || {};
    const currentShiftParams = window.MaaDailyInfrast.buildInfrastShiftParams();
    const schedules = dailyScheduleDraft.slice(0, 8).map((s, idx) => ({
      id: (s.id || `schedule-${idx}`).replace(/[^a-zA-Z0-9_-]/g, "-") || `schedule-${idx}`,
      enabled: !!s.enabled,
      time_utc: s.time_utc || "00:00",
      time_local: s.time_local || "08:00",
      task_type: s.task_type || "InfrastShift",
      params:
        s.task_type === "InfrastShift"
          ? s.attach_params
            ? currentShiftParams
            : s.params || null
          : null,
      last_attempt_date: s.last_attempt_date || null,
      last_result: s.last_result || null,
    }));
    const config = {
      reconnect_enabled: !!$("daily-auto-reconnect")?.checked,
      pause_on_disconnect: prev.pause_on_disconnect !== false,
      screenshot_after_reconnect: prev.screenshot_after_reconnect !== false,
      export_on_failure: !!prev.export_on_failure,
      notifications_enabled: !!$("daily-auto-notify")?.checked,
      webhook_url: $("daily-auto-webhook")?.value?.trim() || null,
      schedules,
    };
    await bridge.runExclusiveOp("daily-auto-save", async () => {
      try {
        if (config.notifications_enabled && "Notification" in window && Notification.permission === "default") {
          await Notification.requestPermission();
        }
        const r = await bridge.rpc("automation.configure", { config });
        bridge.state.automation = {
          ...r.config,
          last_result: r.last_result,
          next_run: r.next_run,
          next_shift: r.next_shift,
          next_infrast: r.next_infrast,
          upcoming: r.upcoming,
          last_webhook: r.last_webhook,
          local_timezone: r.local_timezone,
        };
        dailyAutoDirty = false;
        if (bridge.state) bridge.state.automationDirty = false;
        bridge.toast("基建定时管家配置已保存", "ok");
        await bridge.pollCoreNow();
      } catch (e) {
        bridge.toast(`保存失败：${bridge.errText(e)}`, "err");
      }
      syncAutoDrawer();
    });
  }

  function generateSchedulesFromMultiShift() {
    const bridge = ctx.getBridge();
    const sched = window.MaaDailyInfrast?.getSchedule?.();
    const plans = Array.isArray(sched?.plans) ? sched.plans : [];
    const times = [];
    if (plans.length > 0) {
      for (let i = 0; i < Math.min(8, plans.length); i++) {
        const start = plans[i]?.period?.[0]?.[0];
        if (typeof start === "string" && /^\d{2}:\d{2}$/.test(start.trim())) {
          times.push({ time: start.trim(), shiftIdx: i });
        }
      }
      if (!times.length) {
        const n = Math.min(8, plans.length);
        const step = Math.max(1, Math.floor(24 / n));
        for (let i = 0; i < n; i++) {
          const hh = String((8 + i * step) % 24).padStart(2, "0");
          times.push({ time: `${hh}:00`, shiftIdx: i });
        }
      }
    } else {
      times.push({ time: "08:00", shiftIdx: null }, { time: "16:00", shiftIdx: null }, { time: "00:00", shiftIdx: null });
    }
    dailyScheduleDraft = times.slice(0, 8).map((t, i) => ({
      id: `shift-${i + 1}`,
      enabled: true,
      time_local: t.time,
      time_utc: "00:00",
      task_type: "InfrastShift",
      params: t.shiftIdx != null && sched
        ? { ...window.MaaDailyInfrast.buildInfrastShiftParams(), shift_index: t.shiftIdx, auto_rotate: false }
        : null,
      attach_params: !!sched,
      last_attempt_date: null,
      last_result: null,
    }));
    dailyAutoDirty = true;
    renderScheduleDraftRows();
    syncAutoDrawer();
    bridge?.toast?.(`已生成 ${dailyScheduleDraft.length} 条本地定时草稿（请核对后点击「保存配置」）`, "ok");
  }

  function bindEvents() {
    $("daily-activity-list")?.addEventListener("click", (e) => {
      const btn = e.target.closest("[data-activity-run]");
      if (!btn) return;
      const runId = btn.dataset.activityRun || "";
      if (!runId) {
        ctx.getBridge()?.toast?.("该记录暂无关联 run Trace", "warn");
        return;
      }
      ctx.getBridge()?.openTraceForRun?.(runId);
    });

    for (const id of DAILY_AUTO_IDS) {
      const el = $(id);
      if (!el) continue;
      el.addEventListener("input", () => {
        dailyAutoDirty = true;
        syncAutoDrawer();
      });
      el.addEventListener("change", () => {
        dailyAutoDirty = true;
        syncAutoDrawer();
      });
    }
    $("daily-auto-drawer")?.addEventListener("toggle", (e) => {
      const drawer = e.currentTarget;
      if (!drawer?.open) return;
      requestAnimationFrame(() => {
        drawer.scrollIntoView({
          block: "nearest",
          behavior: ctx.isReducedMotion() ? "auto" : "smooth",
        });
      });
    });

    $("daily-tray-close-min")?.addEventListener("change", (e) => {
      const checked = !!e.target.checked;
      ctx.saveBoolPref("maa.closeToTray", checked);
      void ctx.getBridge()?.setCloseToTray?.(checked);
      syncAutoDrawer();
    });
    $("daily-auto-add-sched")?.addEventListener("click", () => {
      const bridge = ctx.getBridge();
      if (dailyScheduleDraft.length >= 8) {
        bridge?.toast?.("最多支持 8 条本地定时任务", "warn");
        return;
      }
      dailyScheduleDraft.push({
        id: `schedule-${Date.now() % 100000}`,
        enabled: true,
        time_local: "08:00",
        time_utc: "00:00",
        task_type: "InfrastShift",
        params: null,
        attach_params: !!window.MaaDailyInfrast?.getSchedule?.(),
        last_attempt_date: null,
        last_result: null,
      });
      dailyAutoDirty = true;
      renderScheduleDraftRows();
      syncAutoDrawer();
    });
    $("daily-auto-gen-shift")?.addEventListener("click", () => generateSchedulesFromMultiShift());
    $("daily-auto-schedules")?.addEventListener("change", (e) => {
      const row = e.target.closest("[data-sched-idx]");
      if (!row) return;
      const idx = Number(row.dataset.schedIdx);
      const item = dailyScheduleDraft[idx];
      if (!item) return;
      const field = e.target.dataset.schedField;
      if (field === "enabled") item.enabled = !!e.target.checked;
      else if (field === "time_local") item.time_local = e.target.value || "08:00";
      else if (field === "task_type") {
        item.task_type = e.target.value;
        dailyAutoDirty = true;
        renderScheduleDraftRows();
        syncAutoDrawer();
        return;
      } else if (field === "attach_params") {
        item.attach_params = !!e.target.checked;
      }
      dailyAutoDirty = true;
      syncAutoDrawer();
    });
    $("daily-auto-schedules")?.addEventListener("click", (e) => {
      const del = e.target.closest("button[data-sched-del]");
      if (!del) return;
      const idx = Number(del.dataset.schedDel);
      if (Number.isInteger(idx) && idx >= 0 && idx < dailyScheduleDraft.length) {
        dailyScheduleDraft.splice(idx, 1);
        dailyAutoDirty = true;
        renderScheduleDraftRows();
        syncAutoDrawer();
      }
    });
    $("daily-auto-test-webhook")?.addEventListener("click", async () => {
      const bridge = ctx.getBridge();
      if (!bridge?.testWebhook) return;
      await bridge.testWebhook($("daily-auto-webhook")?.value);
      syncAutoDrawer();
    });
    $("daily-auto-save")?.addEventListener("click", () => void saveDailyAutomation());

    $("daily-debrief-dismiss")?.addEventListener("click", () => dismissDebrief());
    $("daily-debrief-trace")?.addEventListener("click", () => {
      ctx.getBridge()?.openTraceForRun?.(currentDebrief?.lastRunId || null);
    });

    $("daily-active-grants")?.addEventListener("click", (e) => {
      const btn = e.target.closest("button[data-daily-revoke]");
      if (!btn) return;
      const gid = btn.dataset.dailyRevoke;
      if (fixtureGrants) {
        fixtureGrants.grants = fixtureGrants.grants.filter((g) => g.id !== gid);
        renderGrantsOnly();
        return;
      }
      const bridge = ctx.getBridge();
      if (!bridge?.canWrite()) return;
      void bridge.runExclusiveOp(`daily-revoke:${gid}`, async () => {
        try {
          await bridge.rpc("policy.revoke", { grant_id: gid });
          bridge.toast("授权已撤销", "ok");
          await bridge.pollCoreNow();
        } catch (err) {
          bridge.toast(`撤销失败：${bridge.errText(err)}`, "err");
        }
      });
    });

    $("daily-btn-revoke-all")?.addEventListener("click", () => {
      if (fixtureGrants) {
        fixtureGrants.grants = [];
        renderGrantsOnly();
        return;
      }
      const bridge = ctx.getBridge();
      if (!bridge?.canWrite()) return;
      const ids = (bridge.state.status?.policy?.grants || []).filter((g) => !g.revoked).map((g) => g.id);
      if (!ids.length) return;
      void bridge.runExclusiveOp("daily-revoke-all", async () => {
        const n = await window.MaaDailyPreflight.revokeGrantIds(ids);
        bridge.toast(`已撤销 ${n} 项临时授权`, "ok");
        await bridge.pollCoreNow();
      });
    });
  }

  window.MaaDailyButler = {
    init,
    bindEvents,
    formatCountdownHms,
    updateNextShiftBar,
    startCountdownTimer,
    renderScheduleDraftRows,
    syncScheduleDraftFromAutomation,
    syncAutoDrawer,
    saveDailyAutomation,
    generateSchedulesFromMultiShift,
    syncGrantDecayTimer,
    renderGrantsOnly,
    setGrantsFixture,
    showDebrief,
    dismissDebrief,
    showDebriefFixture,
    checkStandaloneDebrief,
    extractLatestSanity,
    getRunStartMs,
    findLatestTraceForRun,
    findLatestFinishedInfoForType,
    syncTaskCardTelemetry,
    syncConnBar,
    syncStatusAndGrants,
  };
})();
