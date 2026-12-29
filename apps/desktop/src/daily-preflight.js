// maa-desktop — Daily preflight planner, bounded grant dialog, queue session runner & run banner.
// Pure classic IIFE exposing window.MaaDailyPreflight (zero leaked globals).
(function () {
  "use strict";

  const $ = (id) => document.getElementById(id);

  let ctx = {
    getBridge: () => null,
    esc: (v) => String(v ?? ""),
    getTasks: () => [],
    getSelected: () => new Set(),
    isImplemented: () => true,
    readFightRuns: () => 1,
    readTaskParams: () => ({}),
    syncTaskCardTelemetry: () => {},
    setRunning3d: () => {},
    wasLastInputKeyboard: () => false,
    onSync: () => {},
  };

  let preflightState = null;
  let activeSession = null; // { remainingTaskIds, totalTasks, completedCount, issuedGrantIds, autoRevoke, leaseEpoch, activeRunId, runIds, preSanity, startedAt, advancing }
  let elapsedTimer = null;

  function esc(v) {
    return ctx.esc(v);
  }

  function init(nextCtx) {
    if (nextCtx && typeof nextCtx === "object") {
      ctx = { ...ctx, ...nextCtx };
    }
  }

  function isSessionActive() {
    return !!activeSession;
  }

  function getActiveSession() {
    return activeSession;
  }

  function formatElapsed(ms) {
    const total = Math.max(0, Math.floor(ms / 1000));
    const m = String(Math.floor(total / 60)).padStart(2, "0");
    const s = String(total % 60).padStart(2, "0");
    return `${m}:${s}`;
  }

  function formatTaskParamSummary(type, params) {
    if (type === "GenericFight" && params) {
      const autoText = params.require_auto_deploy ? "强制代理" : "不强制代理";
      return `${params.stage_code || "?"} × ${params.max_runs ?? 1} · 保留≥${params.min_remaining_sanity ?? 0} · ${autoText} · 不碎石不吃药`;
    }
    if (type === "InfrastShift" && params) {
      return window.MaaDailyInfrast.formatInfrastSummary(params);
    }
    if (type === "RecruitAuto") return "自动收满+09:00派遣普通标签";
    if (type === "MallAuto") return "领每日信用+白名单多件 ≤200/500";
    if (type === "Annihilation") return "优先全权委托·无卡跳过";
    if (type === "StartUp") return "start_game_enabled=false";
    return "默认安全参数";
  }

  // ---------------------------------------------------------------- run banner & action buttons
  function syncRunBannerAndActions() {
    const bridge = ctx.getBridge();
    if (!bridge) return;
    const st = bridge.state.status?.state || "unknown";
    const run = bridge.state.status?.current_run;
    const running = st === "running" || st === "paused";
    const opsBadge = $("daily-ops-badge");
    const banner = $("daily-run-banner");
    const preflightBtn = $("daily-btn-preflight");
    const enqueueBtn = $("daily-btn-enqueue-only");
    const selected = ctx.getSelected();
    const selectedCount = ctx.getTasks().filter((d) => selected.has(d.type) && ctx.isImplemented(d.type)).length;

    if (opsBadge) {
      if (st === "error") {
        opsBadge.className = "prts-badge is-error";
        opsBadge.textContent = "异常";
      } else if (running) {
        opsBadge.className = "prts-badge";
        opsBadge.textContent = st === "paused" ? "已暂停" : "运行中";
      } else if (selectedCount > 0 && bridge.state.tasks.some((t) => t.state === "pending")) {
        opsBadge.className = "prts-badge is-risk";
        opsBadge.textContent = "待确认";
      } else {
        opsBadge.className = "prts-badge";
        opsBadge.textContent = "空闲";
      }
    }

    if (banner) {
      banner.hidden = !running;
      if (running) {
        const lamp = $("daily-run-lamp");
        if (lamp) lamp.className = st === "paused" ? "prts-lamp is-confirm" : "prts-lamp is-running";
        if ($("daily-run-title")) {
          $("daily-run-title").textContent = run
            ? `正在执行：${run.task_type} (#${run.task_id})`
            : "正在执行任务";
        }
        if ($("daily-run-node")) {
          $("daily-run-node").textContent = `当前节点：${run?.node || "初始化…"}`;
        }
        const total = activeSession?.totalTasks || Math.max(1, bridge.state.tasks.filter((t) => t.state === "pending" || t.state === "running").length);
        const rem = activeSession
          ? activeSession.remainingTaskIds.filter((id) => bridge.state.tasks.some((t) => t.task_id === id && t.state === "pending")).length
          : 0;
        const done = Math.max(0, total - rem);
        if ($("daily-run-progress-text")) $("daily-run-progress-text").textContent = `${done} / ${total}`;
        if ($("daily-run-progress-fill")) {
          const pct = Math.max(10, Math.min(100, Math.round((done / Math.max(1, total)) * 100)));
          $("daily-run-progress-fill").style.width = `${pct}%`;
        }
        if ($("daily-btn-pause")) {
          $("daily-btn-pause").hidden = st === "paused";
          $("daily-btn-pause").disabled = !!$("btn-pause")?.disabled;
        }
        if ($("daily-btn-resume")) {
          $("daily-btn-resume").hidden = st !== "paused";
          $("daily-btn-resume").disabled = !!$("btn-resume")?.disabled;
        }
        if ($("daily-btn-stop")) $("daily-btn-stop").disabled = !!$("btn-stop")?.disabled;
        if (!elapsedTimer) {
          elapsedTimer = setInterval(() => {
            const base = activeSession?.startedAt || Date.now();
            if ($("daily-run-elapsed")) $("daily-run-elapsed").textContent = formatElapsed(Date.now() - base);
            ctx.syncTaskCardTelemetry();
          }, 1000);
        }
        if ($("daily-run-elapsed") && activeSession?.startedAt) {
          $("daily-run-elapsed").textContent = formatElapsed(Date.now() - activeSession.startedAt);
        }
      } else if (elapsedTimer) {
        clearInterval(elapsedTimer);
        elapsedTimer = null;
      }
    }

    if (preflightBtn) {
      preflightBtn.disabled = !bridge.state.daemon?.connected || running || bridge.state.busy || selectedCount === 0;
      $("daily-cta-wrap")?.classList.toggle("is-disabled", !!preflightBtn.disabled);
    }
    if (enqueueBtn) {
      const daemonOk = !!bridge.state.daemon?.connected;
      enqueueBtn.disabled = !daemonOk || running || bridge.state.busy || !bridge.canWrite() || selectedCount === 0;
      if (!daemonOk) {
        enqueueBtn.title = "等待 maad 守护进程上线";
      } else if (running) {
        enqueueBtn.title = "任务运行中，暂不可入队";
      } else if (selectedCount === 0) {
        enqueueBtn.title = "请先勾选至少一项任务";
      } else if (!bridge.canWrite()) {
        enqueueBtn.title = "需先持有 GUI 控制权（点击右下角「获取/接回控制权」，或点「开始日常行动…」自动申请）";
      } else {
        enqueueBtn.title = "仅将所选任务排入队列，不签发授权、不自动启动";
      }
    }
    ctx.setRunning3d(running);
  }

  // ---------------------------------------------------------------- preflight planning & execution
  function computePreflightPlan() {
    const bridge = ctx.getBridge();
    const tasks = ctx.getTasks();
    const selected = ctx.getSelected();
    const rawDefs = tasks.filter((d) => selected.has(d.type) && ctx.isImplemented(d.type));
    const startupDef = tasks.find((d) => d.type === "StartUp");
    const sanityDef = tasks.find((d) => d.type === "SanityInspect");
    const consumingTypes = new Set([
      "GenericFight",
      "Annihilation",
      "MallAuto",
      "RecruitAuto",
      "MallBuyCredit",
    ]);
    const items = [];
    const grantMap = new Map();
    const safeNames = [];
    const safeSeen = new Set();
    const addSafe = (name) => {
      if (!safeSeen.has(name)) {
        safeSeen.add(name);
        safeNames.push(name);
      }
    };

    for (let i = 0; i < rawDefs.length; i++) {
      const def = rawDefs[i];
      if (rawDefs.length > 1 && i > 0 && startupDef) {
        const prev = rawDefs[i - 1].type;
        const shareRiic = prev === "InfrastCollect" && def.type === "InfrastShift";
        if (
          prev !== "StartUp" &&
          prev !== "SanityInspect" &&
          def.type !== "StartUp" &&
          !shareRiic
        ) {
          items.push({
            def: startupDef,
            params: { start_game_enabled: false },
            displayName: "回到大厅（自动衔接）",
          });
          addSafe(startupDef.name);
        }
      }
      const params = ctx.readTaskParams(def);
      items.push({ def, params });
      if (!def.capability) {
        addSafe(def.name);
      } else {
        const defaultCount =
          typeof def.defaultBudget === "function"
            ? def.defaultBudget(ctx.readFightRuns())
            : def.defaultBudget || 8;
        if (!grantMap.has(def.capability)) {
          grantMap.set(def.capability, {
            capability: def.capability,
            taskTypes: [def.type],
            taskNames: [def.name],
            count: defaultCount,
            scope: "time_window",
          });
        } else {
          const g = grantMap.get(def.capability);
          if (!g.taskTypes.includes(def.type)) g.taskTypes.push(def.type);
          if (!g.taskNames.includes(def.name)) g.taskNames.push(def.name);
          g.count = Math.min(1000, g.count + defaultCount);
        }
      }
    }

    const sanityIdx = rawDefs.findIndex((d) => d.type === "SanityInspect");
    const hasTrailingConsuming =
      sanityIdx >= 0 && rawDefs.slice(sanityIdx + 1).some((d) => consumingTypes.has(d.type));
    if (hasTrailingConsuming && startupDef && sanityDef) {
      items.push({
        def: startupDef,
        params: { start_game_enabled: false },
        displayName: "战后回到大厅",
      });
      items.push({
        def: sanityDef,
        params: {},
        displayName: "战后理智核对",
      });
      addSafe(startupDef.name);
      addSafe(sanityDef.name);
    }

    return {
      items,
      safeNames,
      grants: [...grantMap.values()],
      existingPending: bridge.state.tasks.filter((t) => t.state === "pending"),
    };
  }

  function updatePreflightConfirmDisabled() {
    const confirmBtn = $("pf-btn-confirm");
    if (!confirmBtn || !preflightState) return;
    const queueChoice = document.querySelector('input[name="pf-queue-action"]:checked')?.value || "cancel";
    const appendHint = $("pf-append-hint");
    if (appendHint) {
      appendHint.hidden = preflightState.existingPending.length === 0 || queueChoice !== "append";
    }
    const queueBlocked = preflightState.existingPending.length > 0 && queueChoice === "cancel";
    const hasInfrastShift = preflightState.items.some((it) => it.def.type === "InfrastShift");
    const infrastBlocked =
      hasInfrastShift &&
      (!preflightState.infrastPreview?.ok || !$("pf-infrast-confirm-check")?.checked);
    confirmBtn.disabled = !!preflightState.hasBlockers || queueBlocked || infrastBlocked;
    $("pf-cta-wrap")?.classList.toggle("is-disabled", !!confirmBtn.disabled);
  }

  function setPreflightError(msg) {
    const box = $("pf-error");
    const txt = $("pf-error-text");
    if (!box || !txt) return;
    box.hidden = !msg;
    txt.textContent = msg || "";
  }

  function openPreflightDialog() {
    const bridge = ctx.getBridge();
    if (!bridge) return;
    const dlg = $("preflight-dialog");
    if (!dlg) return;

    let plan;
    try {
      plan = computePreflightPlan();
    } catch (e) {
      bridge.toast(e.message || String(e), "err");
      return;
    }
    if (!plan.items.length) {
      bridge.toast("请先勾选至少一项日常行动", "warn");
      return;
    }

    const daemonOk = !!bridge.state.daemon?.connected;
    const connOk = bridge.state.status?.state === "connected";
    const a = bridge.state.authority;
    const otherOwner = !bridge.canWrite() && a?.owner && a.owner !== "gui";
    const isPc = (bridge.state.status?.connection?.provider || $("conn-provider")?.value) === "pc_window";

    const checks = [];
    checks.push(daemonOk ? "✓ maad 守护进程在线" : "✗ maad 守护进程离线（无法执行）");
    checks.push(connOk ? "✓ 设备已连接且处于空闲态" : "✗ 设备未连接或正在运行任务（请先连接并等待空闲）");
    if (bridge.canWrite()) {
      checks.push(`✓ 本窗口已持有 GUI 控制权（epoch ${a?.epoch ?? "?"}）`);
    } else if (otherOwner) {
      checks.push(`✗ 控制权由 ${bridge.OWNER_LABELS[a.owner] || a.owner} 持有（请先在首页手动「接管」，预检不会自动抢锁）`);
    } else {
      checks.push("• 确认后将先获取 GUI 控制权（无人持锁 / 接回 GUI 租约）");
    }
    if (isPc) {
      checks.push("⚠ PC 窗口前台模式：确认后请将《明日方舟》置前聚焦并避免移动鼠标");
    }

    const infrastItem = plan.items.find((it) => it.def.type === "InfrastShift");
    const infrastSection = $("pf-infrast-preview");
    const infrastBody = $("pf-infrast-preview-body");
    const infrastCheck = $("pf-infrast-confirm-check");
    if (infrastCheck) infrastCheck.checked = false;
    if (infrastSection) infrastSection.hidden = !infrastItem;

    const hasBlockers = !daemonOk || !connOk || !!otherOwner;
    preflightState = {
      ...plan,
      hasBlockers,
      infrastPreview: infrastItem ? { loading: true, ok: false, data: null, error: null } : null,
    };

    if (infrastItem && infrastBody) {
      infrastBody.innerHTML = `<div class="prts-empty-note">正在执行只读预演（零点击）…</div>`;
      const ticketState = preflightState;
      void bridge
        .rpc("infrast.preview_shift", infrastItem.params || {})
        .then((res) => {
          if (preflightState !== ticketState) return;
          preflightState.infrastPreview = { loading: false, ok: !!res?.ok, data: res, error: null };
          infrastBody.innerHTML = window.MaaDailyInfrast.renderInfrastPreviewSummaryHtml(res, false);
          updatePreflightConfirmDisabled();
        })
        .catch((err) => {
          if (preflightState !== ticketState) return;
          const msg = bridge.errText(err);
          preflightState.infrastPreview = { loading: false, ok: false, data: null, error: msg };
          infrastBody.innerHTML = `<div class="prts-red-text">只读预演失败：${esc(msg)}</div>`;
          updatePreflightConfirmDisabled();
        });
    }

    const warnBox = $("pf-queue-warning");
    if (warnBox) {
      const n = plan.existingPending.length;
      warnBox.hidden = n === 0;
      if (n > 0) {
        const previewNames = plan.existingPending.slice(0, 4).map((t) => `#${t.task_id} ${t.task_type}`).join("、");
        if ($("pf-queue-warning-title")) {
          $("pf-queue-warning-title").textContent = `当前队列已有 ${n} 项待执行任务`;
        }
        if ($("pf-queue-warning-detail")) {
          $("pf-queue-warning-detail").textContent = `包含：${previewNames}${n > 4 ? " 等" : ""}。请选择处理方式，未显式选择前无法继续执行。`;
        }
        if ($("pf-queue-replace-label")) {
          $("pf-queue-replace-label").textContent = `清空现有 ${n} 项待执行任务，仅执行本次清单`;
        }
        const cancelRadio = document.querySelector('input[name="pf-queue-action"][value="cancel"]');
        if (cancelRadio) cancelRadio.checked = true;
      }
    }

    if ($("pf-env-checks")) {
      $("pf-env-checks").innerHTML = checks
        .map((line) => {
          const cls = line.startsWith("✗") ? "prts-red-text" : line.startsWith("⚠") ? "prts-amber-text" : "";
          return `<li class="${cls}">${esc(line)}</li>`;
        })
        .join("");
    }

    if ($("pf-task-summary")) {
      $("pf-task-summary").innerHTML = plan.items
        .map((it, idx) => `<li><span class="prts-mono">${idx + 1}.</span> ${esc(it.displayName || it.def.name)} <span class="prts-dim">(${esc(it.def.type)} · ${esc(formatTaskParamSummary(it.def.type, it.params))})</span></li>`)
        .join("");
    }

    if ($("pf-safe-items")) {
      $("pf-safe-items").textContent = plan.safeNames.length
        ? `无需额外临时授权：${plan.safeNames.join("、")}`
        : "本次全部行动均需临时授权。";
    }

    const grantsList = $("pf-grants-list");
    if (grantsList) {
      if (!plan.grants.length) {
        grantsList.innerHTML = `<div class="prts-empty-note">本次无需签发任何新授权。</div>`;
      } else {
        const consumingCaps = new Set(["fight:start", "mall:buy_credit", "recruit:start", "mail:claim"]);
        grantsList.innerHTML = plan.grants
          .map((g, idx) => `<div class="prts-pf-grant-row" data-pf-grant-idx="${idx}">
            <div>
              <div><span class="prts-badge ${consumingCaps.has(g.capability) ? "is-hazard" : "is-risk"}">${esc(g.capability)}</span> <span class="prts-dim">subject=gui</span></div>
              <div class="prts-dim">仅限：${esc(g.taskTypes.join(" / "))}</div>
            </div>
            <select data-pf-scope="${idx}" aria-label="${esc(g.capability)} 作用域">
              <option value="time_window" selected>限时 10 分钟</option>
              <option value="session">本次会话</option>
            </select>
            <label class="prts-pf-count-wrap">
              <span>动作次数上限</span>
              <input data-pf-count="${idx}" type="number" min="1" max="1000" step="1" value="${esc(g.count)}" aria-label="${esc(g.capability)} 动作次数上限（次动作）" />
              <span>次动作</span>
            </label>
          </div>`)
          .join("");
      }
    }

    if ($("pf-auto-revoke-row")) {
      $("pf-auto-revoke-row").hidden = plan.grants.length === 0;
      if ($("pf-auto-revoke")) $("pf-auto-revoke").checked = true;
    }

    setPreflightError("");
    updatePreflightConfirmDisabled();
    dlg.classList.toggle("prts-pointer-open", !ctx.wasLastInputKeyboard());
    if (!dlg.open) dlg.showModal();
    $("pf-btn-cancel")?.focus({ preventScroll: true });
  }

  async function revokeGrantIds(grantIds) {
    const bridge = ctx.getBridge();
    let revoked = 0;
    for (const gid of grantIds) {
      try {
        await bridge.rpc("policy.revoke", { grant_id: gid });
        revoked += 1;
      } catch (_) {
        // ignore if already revoked / expired / daemon unreachable
      }
    }
    return revoked;
  }

  async function executePreflight() {
    const bridge = ctx.getBridge();
    if (!bridge || !preflightState) return;
    const queueChoice = document.querySelector('input[name="pf-queue-action"]:checked')?.value || "cancel";
    if (preflightState.existingPending.length > 0 && queueChoice === "cancel") {
      setPreflightError("当前队列非空：请显式选择「清空」或「追加」，否则不会执行。");
      return;
    }
    if (preflightState.hasBlockers) {
      setPreflightError("前置环境检查未通过，请先修复后再试。");
      return;
    }

    const grantSpecs = [];
    for (let i = 0; i < preflightState.grants.length; i++) {
      const g = preflightState.grants[i];
      const scopeEl = document.querySelector(`[data-pf-scope="${i}"]`);
      const countEl = document.querySelector(`[data-pf-count="${i}"]`);
      const scope = scopeEl?.value === "session" ? "session" : "time_window";
      const count = Number(countEl?.value);
      if (!Number.isInteger(count) || count < 1 || count > 1000) {
        setPreflightError(`${g.capability} 次数预算必须是 1 到 1000 之间的整数。`);
        return;
      }
      grantSpecs.push({ ...g, scope, count });
    }

    const confirmBtn = $("pf-btn-confirm");
    if (confirmBtn) {
      confirmBtn.disabled = true;
      $("pf-cta-wrap")?.classList.add("is-disabled");
    }
    setPreflightError("");

    const issuedGrantIds = [];
    const autoRevoke = $("pf-auto-revoke") ? !!$("pf-auto-revoke").checked : true;
    const preSanity = window.MaaDailyButler?.extractLatestSanity?.()?.current ?? null;

    try {
      if (!bridge.canWrite()) {
        const owner = bridge.state.authority?.owner;
        if (owner && owner !== "gui") {
          throw new Error("控制权已被其他客户端占用，请先在首页手动接管。");
        }
        await bridge.takeControl();
        if (!bridge.canWrite()) {
          throw new Error("未能取得 GUI 控制权，已中止执行。");
        }
      }

      if (preflightState.existingPending.length > 0 && queueChoice === "replace") {
        for (const t of preflightState.existingPending) {
          const ok = await bridge.action("task.remove", { task_id: t.task_id });
          if (!ok) throw new Error(`未能移除待执行任务 #${t.task_id}，已中止。`);
        }
      }

      for (const spec of grantSpecs) {
        const req = {
          capability: spec.capability,
          subject: "gui",
          scope: spec.scope,
          effect: "auto_allow",
          budget: { count: spec.count, daily_limit: spec.count, cooldown_ms: 0 },
          conditions: { allowed_task_types: spec.taskTypes },
          reason: "desktop daily preflight approval",
          ttl_seconds: spec.scope === "time_window" ? 600 : null,
          run_id: null,
        };
        const created = await bridge.rpc("policy.grant", req);
        if (!created?.id) throw new Error(`${spec.capability} 授权未返回 grant_id`);
        issuedGrantIds.push(created.id);
      }

      const appendedIds = [];
      for (const it of preflightState.items) {
        let createdTaskId = null;
        const ok = await bridge.action("task.append", { type: it.def.type, params: it.params }, (r) => {
          createdTaskId = r?.task_id ?? null;
        });
        if (!ok) throw new Error(`排入任务 ${it.def.type} 失败，已中止。`);
        if (createdTaskId != null) appendedIds.push(createdTaskId);
      }

      let startedRunId = null;
      const startOk = await bridge.action("task.start", {}, (r) => {
        startedRunId = r?.run_id || null;
        if (startedRunId) bridge.onNewRun(startedRunId);
      });
      if (!startOk) throw new Error("启动首个任务失败，已回滚临时授权。");

      const remainingTaskIds =
        queueChoice === "append"
          ? bridge.state.tasks.filter((t) => t.state === "pending").map((t) => t.task_id)
          : appendedIds;

      activeSession = {
        remainingTaskIds,
        totalTasks: Math.max(1, remainingTaskIds.length),
        completedCount: 0,
        issuedGrantIds,
        autoRevoke,
        leaseEpoch: bridge.state.epoch,
        activeRunId: startedRunId,
        runIds: startedRunId ? [startedRunId] : [],
        preSanity,
        startedAt: Date.now(),
        advancing: false,
      };

      const dlg = $("preflight-dialog");
      if (dlg?.open) dlg.close();
      bridge.toast(`日常预检通过，已启动队列（临时授权 ${issuedGrantIds.length} 项）`, "ok");
      ctx.onSync();
    } catch (e) {
      if (issuedGrantIds.length > 0) {
        await revokeGrantIds(issuedGrantIds);
        await bridge.pollCoreNow();
      }
      setPreflightError(`${bridge.errText(e)}${issuedGrantIds.length ? "（已自动回滚撤销本次临时授权）" : ""}`);
      updatePreflightConfirmDisabled();
    }
  }

  function findFinishedStatus(runId) {
    const bridge = ctx.getBridge();
    if (!runId || !bridge) return null;
    for (let i = bridge.state.events.length - 1; i >= 0; i--) {
      const ev = bridge.state.events[i];
      if ((ev.kind === "run.finished" || ev.kind === "task.finished") && (ev.run_id === runId || ev.data?.run_id === runId)) {
        return ev.data?.status || null;
      }
    }
    const r = (bridge.state.runs || []).find((x) => x.run_id === runId);
    return r?.status && r.status !== "running" ? r.status : null;
  }

  async function finalizeSession(session, status, note) {
    const bridge = ctx.getBridge();
    const toRevoke = session.autoRevoke ? [...session.issuedGrantIds] : [];
    const revokedCount = toRevoke.length && bridge.canWrite() ? await revokeGrantIds(toRevoke) : 0;
    const postSanity = window.MaaDailyButler?.extractLatestSanity?.()?.current ?? null;
    window.MaaDailyButler?.showDebrief?.({
      status,
      completed: session.completedCount,
      total: session.totalTasks,
      elapsedMs: Date.now() - session.startedAt,
      preSanity: session.preSanity,
      postSanity,
      issuedGrants: session.issuedGrantIds.length,
      revokedGrants: revokedCount,
      lastRunId: session.activeRunId || session.runIds[session.runIds.length - 1] || null,
      note: note || "",
    });
    return revokedCount;
  }

  async function tickSession() {
    const bridge = ctx.getBridge();
    if (!activeSession || activeSession.advancing || !bridge) return;
    const st = bridge.state.status?.state || "unknown";
    const curRun = bridge.state.status?.current_run;

    if (curRun?.run_id) {
      activeSession.activeRunId = curRun.run_id;
      if (!activeSession.runIds.includes(curRun.run_id)) activeSession.runIds.push(curRun.run_id);
      return;
    }
    if (st === "running" || st === "paused" || st === "connecting") return;

    if (
      !bridge.state.daemon?.connected ||
      !bridge.canWrite() ||
      bridge.state.epoch !== activeSession.leaseEpoch ||
      st !== "connected"
    ) {
      const snap = activeSession;
      activeSession = null;
      await finalizeSession(snap, "aborted", "会话异常或控制权变化，已中止队列");
      bridge.toast("会话异常结束，已尝试撤销临时授权", "warn");
      return;
    }

    const lastStatus = findFinishedStatus(activeSession.activeRunId);
    if (lastStatus && lastStatus !== "completed") {
      const snap = activeSession;
      activeSession = null;
      const rev = await finalizeSession(snap, lastStatus === "stopped" ? "stopped" : "failed", `中止状态：${bridge.LABELS[lastStatus] || lastStatus}`);
      bridge.toast(`队列因 ${bridge.LABELS[lastStatus] || lastStatus} 中止${rev ? "，已自动撤销临时授权" : ""}`, "warn");
      void bridge.pollCoreNow();
      return;
    }

    const nextPending = activeSession.remainingTaskIds.filter((id) =>
      bridge.state.tasks.some((t) => t.task_id === id && t.state === "pending"),
    );
    if (lastStatus === "completed") {
      activeSession.completedCount = Math.min(activeSession.totalTasks, Math.max(activeSession.completedCount, activeSession.totalTasks - nextPending.length));
    }

    if (!nextPending.length) {
      const snap = activeSession;
      activeSession = null;
      snap.completedCount = snap.totalTasks;
      const rev = await finalizeSession(snap, "completed", "全部队列行动已完成");
      bridge.toast(rev ? `日常队列完成，已自动撤销 ${rev} 项临时授权` : "日常队列已全部完成", "ok");
      void bridge.pollCoreNow();
      return;
    }

    if (lastStatus !== "completed") return;
    activeSession.advancing = true;
    try {
      let nextRunId = null;
      const ok = await bridge.action("task.start", {}, (r) => {
        nextRunId = r?.run_id || null;
        if (nextRunId) bridge.onNewRun(nextRunId);
      });
      if (!ok) {
        const snap = activeSession;
        activeSession = null;
        if (snap) await finalizeSession(snap, "failed", "启动下一任务失败");
      } else if (activeSession) {
        activeSession.activeRunId = nextRunId;
        if (nextRunId && !activeSession.runIds.includes(nextRunId)) activeSession.runIds.push(nextRunId);
      }
    } finally {
      if (activeSession) activeSession.advancing = false;
    }
  }

  async function enqueueOnly() {
    const bridge = ctx.getBridge();
    if (!bridge) return;
    const selected = ctx.getSelected();
    const defs = ctx.getTasks().filter((d) => selected.has(d.type) && ctx.isImplemented(d.type));
    if (!defs.length) {
      bridge.toast("请先勾选至少一项行动", "warn");
      return;
    }
    await bridge.runExclusiveOp("daily-enqueue-only", async () => {
      let added = 0;
      for (const def of defs) {
        let params;
        try {
          params = ctx.readTaskParams(def);
        } catch (e) {
          bridge.toast(e.message || String(e), "err");
          break;
        }
        const ok = await bridge.action("task.append", { type: def.type, params });
        if (!ok) break;
        added += 1;
      }
      bridge.toast(
        `已排入 ${added}/${defs.length} 项任务（仅入队，未签发授权、未自动启动）`,
        added === defs.length ? "ok" : "err",
      );
    });
  }

  function bindEvents() {
    $("daily-btn-pause")?.addEventListener("click", () => $("btn-pause")?.click());
    $("daily-btn-resume")?.addEventListener("click", () => $("btn-resume")?.click());
    $("daily-btn-stop")?.addEventListener("click", () => $("btn-stop")?.click());
    $("daily-btn-enqueue-only")?.addEventListener("click", () => void enqueueOnly());
    $("daily-btn-preflight")?.addEventListener("click", () => openPreflightDialog());

    const pfDlg = $("preflight-dialog");
    $("pf-btn-close")?.addEventListener("click", () => pfDlg?.close());
    $("pf-btn-cancel")?.addEventListener("click", () => pfDlg?.close());
    pfDlg?.addEventListener("keydown", () => {
      pfDlg.classList.remove("prts-pointer-open");
    });
    pfDlg?.addEventListener("change", (e) => {
      if (e.target.name === "pf-queue-action" || e.target.id === "pf-infrast-confirm-check") {
        updatePreflightConfirmDisabled();
      }
    });
    $("pf-btn-confirm")?.addEventListener("click", () => void executePreflight());
  }

  window.MaaDailyPreflight = {
    init,
    bindEvents,
    computePreflightPlan,
    updatePreflightConfirmDisabled,
    openPreflightDialog,
    revokeGrantIds,
    executePreflight,
    enqueueOnly,
    formatElapsed,
    syncRunBannerAndActions,
    tickSession,
    isSessionActive,
    getActiveSession,
  };
})();
