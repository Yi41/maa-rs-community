// maa-desktop Phase 1 — PRTS Daily Home, 6-Layer Holographic Deck, Access Splash,
// Live Vision Target-Lock HUD, TTL Decay Safety Gates, Post-Op Debrief & Preflight Modal.
// Pure classic JS (no build step). Loaded after daily-infrast.js, daily-butler.js, daily-preflight.js.
(function () {
  "use strict";

  const $ = (id) => document.getElementById(id);

  const DAILY_TASKS = [
    {
      type: "StartUp",
      name: "回到主界面大厅",
      desc: "自动识别当前界面并安全退回大厅（严禁启动/切换账号）",
      capability: null,
      safeTag: "安全导航",
      params: () => ({ start_game_enabled: false }),
    },
    {
      type: "SanityInspect",
      name: "理智体检",
      desc: "只读识别当前理智数值，不触发任何游戏点击",
      capability: null,
      safeTag: "只读",
      params: () => ({}),
    },
    {
      type: "MailClaim",
      name: "邮件领取",
      desc: "仅收取普通安全附件（红线奖励自动跳过，不删邮件）",
      capability: "mail:claim",
      riskTag: "领取邮件",
      defaultBudget: 6,
      params: () => ({}),
    },
    {
      type: "Award",
      name: "日常领奖",
      desc: "收取日常任务/周常可确认常规奖励",
      capability: null,
      safeTag: "安全领奖",
      params: () => ({}),
    },
    {
      type: "InfrastCollect",
      name: "基建收获",
      desc: "一键收取已确认通知栏的制造/贸易/信赖，不换班不用无人机",
      capability: "infrast:collect",
      riskTag: "写入基建",
      defaultBudget: 8,
      params: () => ({}),
    },
    {
      type: "InfrastShift",
      name: "基建换班",
      desc: "支持社区排班 JSON 导入、多班倒、心情阈值进宿舍、无人机加速与只读预演",
      capability: "infrast:collect",
      riskTag: "写入基建",
      defaultBudget: 24,
      isInfrastShift: true,
      params: () => window.MaaDailyInfrast.buildInfrastShiftParams(),
    },
    {
      type: "MallInspect",
      name: "信用商店巡检",
      desc: "只读识别信用商店列表与余额，不购买任何商品",
      capability: null,
      safeTag: "只读",
      params: () => ({}),
    },
    {
      type: "MallAuto",
      name: "信用商店自动买满",
      desc: "领每日信用点并按白名单多件购买普通材料（单件≤200 / 每日≤500）",
      capability: "mall:buy_credit",
      riskTag: "消耗信用点",
      isHazard: true,
      defaultBudget: 10,
      params: () => ({}),
    },
    {
      type: "MallBuyCredit",
      name: "信用商店购买",
      desc: "保守单次购买：仅用免费信用点购买 ≤50 白名单普通材料",
      capability: "mall:buy_credit",
      riskTag: "消耗信用点",
      isHazard: true,
      defaultBudget: 1,
      params: () => ({}),
    },
    {
      type: "RecruitAuto",
      name: "公开招募自动收发",
      desc: "收取已完成槽位并按 09:00 派遣普通标签（跳过稀有/高资）",
      capability: "recruit:start",
      riskTag: "消耗公招券",
      isHazard: true,
      defaultBudget: 4,
      params: () => ({}),
    },
    {
      type: "Annihilation",
      name: "每周剿灭代理",
      desc: "优先使用 PRTS 全权委托代理卡（无卡默认安全跳过）",
      capability: "fight:start",
      riskTag: "消耗理智",
      isHazard: true,
      defaultBudget: 15,
      params: () => ({}),
    },
    {
      type: "GenericFight",
      name: "通用代理作战",
      desc: "单关代理指挥刷图（固定不碎石、不吃理智药）",
      capability: "fight:start",
      riskTag: "消耗理智",
      isHazard: true,
      defaultBudget: (runs) => Math.max(1, Math.min(100, runs * 8)),
      isFight: true,
    },
  ];

  const DEFAULT_SELECTED = ["SanityInspect", "Award", "InfrastCollect", "MallInspect"];
  const PRESETS = {
    readonly: ["SanityInspect", "MallInspect"],
    safe: ["SanityInspect", "Award", "InfrastCollect", "MallInspect"],
    fight: ["SanityInspect", "Award", "InfrastCollect", "GenericFight"],
    full_daily: [
      "StartUp",
      "SanityInspect",
      "MailClaim",
      "InfrastCollect",
      "InfrastShift",
      "MallAuto",
      "RecruitAuto",
      "Annihilation",
      "GenericFight",
      "Award",
    ],
  };

  let bridge = null;
  let initialized = false;
  let catalogHydrated = false;
  let lastTaskListSig = "";
  const selected = new Set(DEFAULT_SELECTED);
  let previewData = null; // { frameId, width, height, ts, mode, dataUrl, detections }
  let lightboxData = null; // { width, height, detections }
  let previewPending = false;
  let lastInputWasKeyboard = false;
  let lightboxReturnFocus = null;
  let pointerListenerAttached = false;
  let lastGlobalFlatten = null;
  let lastRightFlatten = null;

  // Vision HUD observer & live trace auto-follow
  let visionHudEnabled = loadBoolPref("maa.visionHud", true);
  let autoFollowEnabled = loadBoolPref("maa.autoFollow", true);
  let lastAutoFollowAt = 0;
  let autoFollowInFlight = false;
  let previewResizeObserver = null;
  let lightboxResizeObserver = null;

  const reducedMotionQuery = window.matchMedia
    ? window.matchMedia("(prefers-reduced-motion: reduce)")
    : { matches: false, addEventListener: null };

  function loadBoolPref(key, fallback) {
    try {
      const v = localStorage.getItem(key);
      if (v === "0" || v === "false") return false;
      if (v === "1" || v === "true") return true;
      return fallback;
    } catch (_) {
      return fallback;
    }
  }

  function saveBoolPref(key, on) {
    try {
      localStorage.setItem(key, on ? "1" : "0");
    } catch (_) {
      // ignore storage failure
    }
  }

  const LAYER_MASS = [
    { key: "far", alpha: 0.08 },
    { key: "optics", alpha: 0.11 },
    { key: "base", alpha: 0.14 },
    { key: "sheen", alpha: 0.17 },
    { key: "fore", alpha: 0.20 },
  ];
  const INERTIA_EPS = 0.0008;

  const state3d = {
    enabled: true,
    focused: typeof document.hasFocus === "function" ? document.hasFocus() : true,
    hidden: !!document.hidden,
    reducedMotion: !!reducedMotionQuery.matches,
    running: false,
    hasLiveImage: false,
    targetX: 0,
    targetY: 0,
    mass: {
      far: { x: 0, y: 0 },
      optics: { x: 0, y: 0 },
      base: { x: 0, y: 0 },
      sheen: { x: 0, y: 0 },
      fore: { x: 0, y: 0 },
    },
    clientX: 640,
    clientY: 420,
    rafId: 0,
    previewOverride: false,
  };

  function pad4(n) {
    return String(Math.max(0, Math.min(9999, Math.round(n)))).padStart(4, "0");
  }

  function shouldGlobalFlatten() {
    if (state3d.previewOverride) return false;
    const home = $("daily-home");
    return (
      !state3d.enabled ||
      !state3d.focused ||
      state3d.hidden ||
      state3d.reducedMotion ||
      state3d.running ||
      !home ||
      !!home.hidden
    );
  }

  function setSmoothFlatten(el, active) {
    if (!el) return;
    if (state3d.reducedMotion) {
      el.classList.remove("is-smooth-flatten");
      return;
    }
    el.classList.toggle("is-smooth-flatten", !!active);
  }

  function zeroAllMasses() {
    for (const m of Object.values(state3d.mass)) {
      m.x = 0;
      m.y = 0;
    }
  }

  // ---------------------------------------------------------------- 6-layer zero-focal-plane deck (Option A)
  function applyPerspectiveTransforms(smoothTransition) {
    const planeFar = $("daily-plane-far");
    const planeOptics = $("daily-plane-optics");
    const leftBases = Array.from(document.querySelectorAll('[data-depth-base="left"]'));
    const rightBases = Array.from(document.querySelectorAll('[data-depth-base="right"]'));
    const leftSheens = Array.from(document.querySelectorAll('[data-depth-sheen="left"]'));
    const rightSheens = Array.from(document.querySelectorAll('[data-depth-sheen="right"]'));
    const foreCorners = $("daily-foreglass-corners");
    const railTop = $("daily-rail-top");
    const railLeft = $("daily-rail-left");
    const railRight = $("daily-rail-right");
    const vernierX = $("daily-vernier-x");
    const vernierY = $("daily-vernier-y");
    const vernierY2 = $("daily-vernier-y2");
    const coordsEl = $("daily-sight-coords");
    const home = $("daily-home");

    const globalFlat = shouldGlobalFlatten();
    const rightFlat = globalFlat || state3d.hasLiveImage;
    const pausedAnim = !state3d.focused || state3d.hidden;
    if (home) {
      home.classList.toggle("is-paused-anim", pausedAnim);
      home.classList.toggle("is-task-running", state3d.running);
    }
    $("preflight-dialog")?.classList.toggle("is-paused-anim", pausedAnim);
    $("frame-lightbox")?.classList.toggle("is-paused-anim", pausedAnim);
    $("prts-splash")?.classList.toggle("is-paused-anim", pausedAnim);

    const smoothAll = !state3d.previewOverride && (smoothTransition || lastGlobalFlatten !== globalFlat);
    const smoothRight = !state3d.previewOverride && (smoothTransition || lastRightFlatten !== rightFlat);

    for (const el of [planeFar, planeOptics, ...leftBases, ...leftSheens, foreCorners, vernierX, vernierY, vernierY2]) {
      setSmoothFlatten(el, smoothAll);
    }
    for (const el of [...rightBases, ...rightSheens]) {
      setSmoothFlatten(el, smoothRight);
    }
    lastGlobalFlatten = globalFlat;
    lastRightFlatten = rightFlat;

    // L4 (panels, connection bar, buttons, sanity cards) is permanently locked at focal zero (0, 0).
    if (globalFlat) {
      if (state3d.rafId) {
        cancelAnimationFrame(state3d.rafId);
        state3d.rafId = 0;
      }
      state3d.targetX = 0;
      state3d.targetY = 0;
      zeroAllMasses();

      if (planeFar) planeFar.style.transform = "translate3d(0px, 0px, 0px)";
      if (planeOptics) planeOptics.style.transform = "translate3d(0px, 0px, 0px)";
      for (const el of [...leftBases, ...rightBases]) el.style.transform = "translate3d(0px, 0px, 0px)";
      for (const el of [...leftSheens, ...rightSheens]) {
        el.style.transform = "translate3d(0px, 0px, 0px)";
        el.classList.add("is-sheen-off");
      }
      if (foreCorners) foreCorners.style.transform = "translate3d(0px, 0px, 0px)";

      if (vernierX) {
        vernierX.style.opacity = "0.3";
        const tw = railTop ? Math.max(0, railTop.clientWidth - 24) : 0;
        vernierX.style.transform = `translate3d(${(tw * 0.5).toFixed(2)}px, 0px, 0px)`;
      }
      if (vernierY) {
        vernierY.style.opacity = "0.3";
        const th = railLeft ? Math.max(0, railLeft.clientHeight - 24) : 0;
        vernierY.style.transform = `translate3d(0px, ${(th * 0.5).toFixed(2)}px, 0px)`;
      }
      if (vernierY2) {
        vernierY2.style.opacity = "0.3";
        const th2 = railRight ? Math.max(0, railRight.clientHeight - 24) : 0;
        vernierY2.style.transform = `translate3d(0px, ${(th2 * 0.5).toFixed(2)}px, 0px)`;
      }
      if (coordsEl) coordsEl.textContent = state3d.running ? "SIGHT // RUNNING" : "SIGHT // LOCKED";
    } else {
      const { far, optics, base, sheen, fore } = state3d.mass;
      if (planeFar) planeFar.style.transform = `translate3d(${(-far.x * 16).toFixed(2)}px, ${(-far.y * 9).toFixed(2)}px, 0px)`;
      if (planeOptics) planeOptics.style.transform = `translate3d(${(-optics.x * 10).toFixed(2)}px, ${(-optics.y * 5.5).toFixed(2)}px, 0px)`;
      for (const el of leftBases) el.style.transform = `translate3d(${(-base.x * 4).toFixed(2)}px, ${(-base.y * 2.5).toFixed(2)}px, 0px)`;
      for (const el of rightBases) {
        el.style.transform = rightFlat ? "translate3d(0px, 0px, 0px)" : `translate3d(${(-base.x * 4).toFixed(2)}px, ${(-base.y * 2.5).toFixed(2)}px, 0px)`;
      }
      for (const el of leftSheens) {
        el.classList.remove("is-sheen-off");
        el.style.transform = `translate3d(${(sheen.x * 18).toFixed(2)}px, ${(sheen.y * 8).toFixed(2)}px, 0px)`;
      }
      for (const el of rightSheens) {
        el.classList.toggle("is-sheen-off", rightFlat);
        el.style.transform = rightFlat ? "translate3d(0px, 0px, 0px)" : `translate3d(${(sheen.x * 18).toFixed(2)}px, ${(sheen.y * 8).toFixed(2)}px, 0px)`;
      }
      if (foreCorners) foreCorners.style.transform = `translate3d(${(fore.x * 6).toFixed(2)}px, ${(fore.y * 3.5).toFixed(2)}px, 0px)`;

      if (vernierX && railTop) {
        const tw = Math.max(0, railTop.clientWidth - 24);
        const rx = Math.max(0, Math.min(tw, ((fore.x + 1) * 0.5) * tw));
        vernierX.style.opacity = "1";
        vernierX.style.transform = `translate3d(${rx.toFixed(2)}px, 0px, 0px)`;
      }
      if (vernierY && railLeft) {
        const th = Math.max(0, railLeft.clientHeight - 24);
        const ry = Math.max(0, Math.min(th, ((fore.y + 1) * 0.5) * th));
        vernierY.style.opacity = "1";
        vernierY.style.transform = `translate3d(0px, ${ry.toFixed(2)}px, 0px)`;
      }
      if (vernierY2 && railRight) {
        const th2 = Math.max(0, railRight.clientHeight - 24);
        const ry2 = Math.max(0, Math.min(th2, ((fore.y + 1) * 0.5) * th2));
        vernierY2.style.opacity = "0.55";
        vernierY2.style.transform = `translate3d(0px, ${ry2.toFixed(2)}px, 0px)`;
      }
      if (coordsEl) coordsEl.textContent = `SIGHT // X ${pad4(state3d.clientX)} · Y ${pad4(state3d.clientY)} · Z+2`;
    }

    syncPointerParallaxListener();
    window.MaaDailyButler?.syncGrantDecayTimer?.();
  }

  function stepParallaxFrame() {
    state3d.rafId = 0;
    if (shouldGlobalFlatten()) {
      applyPerspectiveTransforms(true);
      return;
    }
    let moving = false;
    for (const spec of LAYER_MASS) {
      const m = state3d.mass[spec.key];
      const dx = state3d.targetX - m.x;
      const dy = state3d.targetY - m.y;
      if (Math.abs(dx) < INERTIA_EPS && Math.abs(dy) < INERTIA_EPS) {
        m.x = state3d.targetX;
        m.y = state3d.targetY;
      } else {
        m.x += dx * spec.alpha;
        m.y += dy * spec.alpha;
        moving = true;
      }
    }
    applyPerspectiveTransforms(false);
    if (moving) state3d.rafId = requestAnimationFrame(stepParallaxFrame);
  }

  function onPointerMove(e) {
    if (shouldGlobalFlatten()) return;
    if ($("prts-stage")?.classList.contains("is-tx-active")) return;
    state3d.previewOverride = false;
    const w = Math.max(1, window.innerWidth);
    const h = Math.max(1, window.innerHeight);
    state3d.clientX = e.clientX;
    state3d.clientY = e.clientY;
    state3d.targetX = Math.max(-1, Math.min(1, (e.clientX / w) * 2 - 1));
    state3d.targetY = Math.max(-1, Math.min(1, (e.clientY / h) * 2 - 1));
    if (!state3d.rafId) state3d.rafId = requestAnimationFrame(stepParallaxFrame);
  }

  function syncPointerParallaxListener() {
    const need = !shouldGlobalFlatten() && !state3d.previewOverride;
    if (need && !pointerListenerAttached) {
      window.addEventListener("pointermove", onPointerMove, { passive: true });
      pointerListenerAttached = true;
    } else if (!need && pointerListenerAttached) {
      window.removeEventListener("pointermove", onPointerMove);
      pointerListenerAttached = false;
      if (!state3d.previewOverride) {
        state3d.targetX = 0;
        state3d.targetY = 0;
        zeroAllMasses();
      }
    }
  }

  function setDepthPreviewOffset(nx, ny) {
    state3d.previewOverride = true;
    state3d.enabled = true;
    const tx = Math.max(-1, Math.min(1, Number(nx) || 0));
    const ty = Math.max(-1, Math.min(1, Number(ny) || 0));
    state3d.targetX = tx;
    state3d.targetY = ty;
    for (const m of Object.values(state3d.mass)) {
      m.x = tx;
      m.y = ty;
    }
    state3d.clientX = Math.round(((tx + 1) * 0.5) * window.innerWidth);
    state3d.clientY = Math.round(((ty + 1) * 0.5) * window.innerHeight);
    applyPerspectiveTransforms(false);
  }

  function setRunning3d(running) {
    const prevRun = state3d.running;
    state3d.running = !!running;
    if (prevRun !== state3d.running) applyPerspectiveTransforms(true);
  }

  window.MaaSplash?.configure?.({
    getBridge: () => bridge,
    getReducedMotion: () => state3d.reducedMotion,
  });

  window.MaaVisionHud?.configure?.({
    getBridge: () => bridge,
    getPreviewData: () => previewData,
    getLightboxData: () => lightboxData,
    isVisionHudEnabled: () => visionHudEnabled,
    setVisionHudEnabled: (on) => { visionHudEnabled = !!on; },
    saveVisionPref: (on) => saveBoolPref("maa.visionHud", !!on),
  });

  // ---------------------------------------------------------------- task checklist, fight prefs & presets
  function esc(v) {
    return bridge ? bridge.esc(v) : String(v ?? "");
  }

  function isImplemented(taskType) {
    const cat = bridge?.state?.catalog || [];
    if (!cat.length) return true;
    return cat.some((e) => e.type === taskType && e.implemented === true);
  }

  function readFightRuns() {
    const n = Number($("gf-max-runs")?.value || 1);
    return Number.isInteger(n) && n >= 1 && n <= 999 ? n : 1;
  }

  function readTaskParams(def) {
    if (def.isFight) return bridge.buildGenericFightParams(false);
    return def.params();
  }

  function hydrateSelectionFromCatalog() {
    const cat = bridge?.state?.catalog || [];
    if (!cat.length || catalogHydrated) return;
    catalogHydrated = true;
    for (const t of [...selected]) {
      if (!cat.some((e) => e.type === t && e.implemented === true)) selected.delete(t);
    }
    renderTaskList();
  }

  function renderTaskList() {
    const box = $("daily-task-list");
    if (!box || !bridge) return;
    const daemonOk = !!bridge.state.daemon?.connected;
    const runActive = ["running", "paused", "connecting"].includes(bridge.state.status?.state || "");
    const stageVal = $("gf-stage-code")?.value || "1-7";
    const runsVal = $("gf-max-runs")?.value || "1";
    const minSanVal = $("gf-min-sanity")?.value || "0";
    const reqAuto = $("gf-require-auto") ? !!$("gf-require-auto").checked : true;

    box.innerHTML = DAILY_TASKS.map((def) => {
      const impl = isImplemented(def.type);
      const checked = impl && selected.has(def.type);
      const disabled = !impl || runActive;
      const badges = [];
      if (def.safeTag) badges.push(`<span class="prts-badge">${esc(def.safeTag)}</span>`);
      if (def.riskTag) badges.push(`<span class="prts-badge ${def.isHazard ? "is-hazard" : "is-risk"}">${esc(def.riskTag)}</span>`);
      if (def.capability) badges.push(`<span class="prts-badge prts-mono">${esc(def.capability)}</span>`);
      if (daemonOk && !impl) badges.push(`<span class="prts-badge is-error">未实现</span>`);

      const stageUpper = String(stageVal || "").trim().toUpperCase();
      const quickPicks = window.MaaDailyPresets?.STAGE_QUICK_PICKS || ["1-7", "CE-6", "LS-6", "AP-5", "CA-5"];
      const chipsHtml = quickPicks
        .map((code) => `<button type="button" class="prts-stage-chip${stageUpper === code ? " is-active" : ""}" data-stage-pick="${esc(code)}" ${disabled ? "disabled" : ""}>${esc(code)}</button>`)
        .join("");

      const fightPanel = def.isFight && checked
        ? `<div class="prts-fight-params" data-fight-panel="1">
            <div class="prts-stage-picks" role="group" aria-label="常用关卡快捷选择">
              <span class="prts-stage-picks-label">常用关卡</span>
              ${chipsHtml}
            </div>
            <label class="prts-field">
              <span>关卡代号</span>
              <input id="daily-gf-stage" type="text" spellcheck="false" value="${esc(stageVal)}" placeholder="1-7" ${disabled ? "disabled" : ""} />
            </label>
            <label class="prts-field">
              <span>次数</span>
              <input id="daily-gf-runs" type="number" min="1" max="999" step="1" value="${esc(runsVal)}" ${disabled ? "disabled" : ""} />
            </label>
            <label class="prts-field">
              <span>保留理智</span>
              <input id="daily-gf-min-sanity" type="number" min="0" max="999" step="1" value="${esc(minSanVal)}" ${disabled ? "disabled" : ""} />
            </label>
            <label class="prts-fight-guard">
              <input id="daily-gf-auto" type="checkbox" ${reqAuto ? "checked" : ""} ${disabled ? "disabled" : ""} />
              <span>强制代理指挥勾选（严禁碎石、严禁吃理智药）</span>
            </label>
          </div>`
        : "";

      const infrastPanel = def.isInfrastShift && checked ? window.MaaDailyInfrast.renderInfrastShiftPanel(disabled) : "";

      return `<div class="prts-card-wrap${disabled ? " is-disabled" : ""}">
        <div class="prts-task-card${checked ? " is-selected" : ""}" data-card-type="${esc(def.type)}">
          <span class="prts-card-bar" aria-hidden="true"></span>
          <span class="prts-card-edge" aria-hidden="true"></span>
          <label class="prts-task-row">
            <div class="prts-task-main">
              <input type="checkbox" class="prts-task-check" data-daily-task="${esc(def.type)}" ${checked ? "checked" : ""} ${disabled ? "disabled" : ""} />
              <div class="prts-task-text">
                <div class="prts-task-name">${esc(def.name)}<span class="prts-task-code">${esc(def.type)}</span></div>
                <div class="prts-task-desc">${esc(def.desc)}</div>
              </div>
            </div>
            <div class="prts-task-badges">${badges.join("")}</div>
          </label>
          <div class="prts-task-telemetry" data-telemetry-for="${esc(def.type)}" hidden></div>
          ${fightPanel}
          ${infrastPanel}
        </div>
      </div>`;
    }).join("");

    const selectedDefs = DAILY_TASKS.filter((d) => selected.has(d.type) && isImplemented(d.type));
    const caps = new Set(selectedDefs.map((d) => d.capability).filter(Boolean));
    const summaryEl = $("daily-selection-summary");
    if (summaryEl) {
      summaryEl.textContent = selectedDefs.length
        ? caps.size
          ? `已选 ${selectedDefs.length} 项 · 涉及 ${caps.size} 类受控授权`
          : `已选 ${selectedDefs.length} 项 · 全部只读/安全`
        : "尚未选择任何行动";
    }
    window.MaaDailyButler.syncTaskCardTelemetry();
  }

  function readCurrentFightPrefs() {
    const stageRaw = $("daily-gf-stage")?.value ?? $("gf-stage-code")?.value ?? "1-7";
    const runsRaw = Number($("daily-gf-runs")?.value ?? $("gf-max-runs")?.value ?? 1);
    const minRaw = Number($("daily-gf-min-sanity")?.value ?? $("gf-min-sanity")?.value ?? 0);
    const reqAutoEl = $("daily-gf-auto") || $("gf-require-auto");
    return {
      stageCode: String(stageRaw).trim() || "1-7",
      maxRuns: Number.isInteger(runsRaw) && runsRaw >= 1 && runsRaw <= 999 ? runsRaw : 1,
      minSanity: Number.isInteger(minRaw) && minRaw >= 0 && minRaw <= 999 ? minRaw : 0,
      requireAuto: reqAutoEl ? !!reqAutoEl.checked : true,
    };
  }

  function applyFightPrefsToLegacy(prefs) {
    if (!prefs) return;
    if ($("gf-stage-code")) $("gf-stage-code").value = prefs.stageCode || "1-7";
    if ($("gf-max-runs")) $("gf-max-runs").value = String(prefs.maxRuns ?? 1);
    if ($("gf-min-sanity")) $("gf-min-sanity").value = String(prefs.minSanity ?? 0);
    if ($("gf-require-auto")) $("gf-require-auto").checked = prefs.requireAuto !== false;
  }

  function syncStageChipActive(stageVal) {
    const upper = String(stageVal || "").trim().toUpperCase();
    document.querySelectorAll("#daily-task-list button[data-stage-pick]").forEach((btn) => {
      btn.classList.toggle("is-active", btn.dataset.stagePick === upper);
    });
  }

  function persistFightPrefs() {
    window.MaaDailyPresets?.saveFightPrefs?.(readCurrentFightPrefs());
  }

  function syncFightInputsToLegacy(target) {
    if (target.id === "daily-gf-stage" && $("gf-stage-code")) $("gf-stage-code").value = target.value;
    if (target.id === "daily-gf-runs" && $("gf-max-runs")) $("gf-max-runs").value = target.value;
    if (target.id === "daily-gf-min-sanity" && $("gf-min-sanity")) $("gf-min-sanity").value = target.value;
    if (target.id === "daily-gf-auto" && $("gf-require-auto")) $("gf-require-auto").checked = target.checked;
  }

  function renderCustomPresets() {
    const box = $("daily-custom-presets");
    const saveBtn = $("daily-btn-save-preset");
    const api = window.MaaDailyPresets;
    if (!box || !api) return;
    const list = api.loadCustomPresets();
    box.innerHTML = list.length
      ? list
          .map((p) => `<span class="prts-custom-preset-chip">
            <button type="button" class="prts-custom-preset-apply" data-custom-preset="${esc(p.id)}" title="应用方案：${esc(p.name)}（${esc(p.tasks.join(" / "))}）">${esc(p.name)}</button>
            <button type="button" class="prts-custom-preset-del" data-preset-delete="${esc(p.id)}" aria-label="删除方案 ${esc(p.name)}" title="删除方案">×</button>
          </span>`)
          .join("")
      : "";
    if (saveBtn) {
      const full = list.length >= api.MAX_CUSTOM_PRESETS;
      saveBtn.disabled = full;
      saveBtn.title = full
        ? `已达上限（${api.MAX_CUSTOM_PRESETS} 个），请先删除旧方案`
        : "保存当前勾选任务与刷图参数为本地方案（最多 6 个）";
    }
  }

  function openPresetBar() {
    const bar = $("daily-preset-bar");
    const input = $("daily-preset-name");
    if (!bar || !input) return;
    bar.hidden = false;
    input.value = "";
    input.focus();
  }

  function closePresetBar() {
    const bar = $("daily-preset-bar");
    if (bar) bar.hidden = true;
    if ($("daily-preset-name")) $("daily-preset-name").value = "";
  }

  function confirmSaveCustomPreset() {
    const api = window.MaaDailyPresets;
    const input = $("daily-preset-name");
    if (!api || !input) return;
    const name = input.value.trim();
    if (!name) {
      bridge?.toast?.("请输入方案名称", "warn");
      input.focus();
      return;
    }
    const tasks = DAILY_TASKS.filter((d) => selected.has(d.type) && isImplemented(d.type)).map((d) => d.type);
    if (!tasks.length) {
      bridge?.toast?.("请先勾选至少一项任务", "warn");
      return;
    }
    const fightPrefs = tasks.includes("GenericFight") ? readCurrentFightPrefs() : null;
    const res = api.saveCustomPreset({ name, tasks, fightPrefs });
    if (!res.ok) {
      bridge?.toast?.(res.reason === "limit" ? `最多只能保存 ${api.MAX_CUSTOM_PRESETS} 个自定义方案` : "方案名称或任务无效", "warn");
      return;
    }
    closePresetBar();
    renderCustomPresets();
    bridge?.toast?.(`已保存方案：${res.preset.name}`, "ok");
  }

  function applyCustomPresetById(id) {
    const api = window.MaaDailyPresets;
    if (!api) return;
    const entry = api.loadCustomPresets().find((p) => p.id === id);
    if (!entry) return;
    selected.clear();
    for (const t of entry.tasks) {
      if (isImplemented(t)) selected.add(t);
    }
    if (entry.fightPrefs) {
      applyFightPrefsToLegacy(entry.fightPrefs);
      api.saveFightPrefs(entry.fightPrefs);
    }
    renderTaskList();
    window.MaaDailyPreflight.syncRunBannerAndActions();
    bridge?.toast?.(`已应用方案：${entry.name}`, "ok");
  }

  // ---------------------------------------------------------------- preview / autofollow / lightbox
  function syncPreviewControls() {
    if (!bridge) return;
    const capBtn = $("daily-btn-capture");
    const traceBtn = $("daily-btn-load-trace-frame");
    const modeBadge = $("daily-preview-mode");
    const connected = bridge.state.status?.state === "connected";
    if (capBtn) {
      capBtn.disabled = !bridge.state.daemon?.connected || !connected || previewPending || bridge.state.busy;
      capBtn.textContent = previewPending ? "抓取中…" : "抓取画面";
    }
    if (traceBtn) {
      traceBtn.disabled = !bridge.state.daemon?.connected || !window.MaaVisionHud.findLatestTraceWithVision() || previewPending;
    }
    if (modeBadge && !previewData) modeBadge.textContent = bridge.canWrite() ? "控制权抓帧" : "只读待机";
  }

  function applyPreviewFrame(frame, modeLabel, base64Png, detections, monitorTag) {
    const fw = frame.width || 1280;
    const fh = frame.height || 720;
    previewData = {
      frameId: frame.frame_id,
      width: fw,
      height: fh,
      ts: bridge ? bridge.fmtTime(new Date().toISOString()) : "--:--:--",
      mode: modeLabel,
      dataUrl: `data:image/png;base64,${base64Png}`,
      detections: Array.isArray(detections)
        ? detections
        : window.MaaVisionHud.extractVisionDetectionsForFrame(frame.frame_id, null, fw, fh),
    };
    const img = $("daily-preview-img");
    const ph = $("daily-preview-placeholder");
    const stage = $("daily-preview-stage");
    if (img) {
      img.src = previewData.dataUrl;
      img.hidden = false;
    }
    if (ph) ph.hidden = true;
    if (stage) stage.classList.add("has-image");
    const tagEl = $("daily-monitor-tag");
    if (tagEl) {
      const tagText = monitorTag || "PRTS // LIVE FEED";
      tagEl.textContent = tagText;
      tagEl.title = tagText;
    }
    if ($("daily-preview-mode")) $("daily-preview-mode").textContent = modeLabel;
    if ($("daily-preview-id")) $("daily-preview-id").textContent = `帧号：${frame.frame_id}`;
    if ($("daily-preview-dim")) $("daily-preview-dim").textContent = `${fw}×${fh}`;
    if ($("daily-preview-time")) $("daily-preview-time").textContent = previewData.ts;
    state3d.hasLiveImage = true;
    applyPerspectiveTransforms(true);
    window.MaaVisionHud.refreshPreviewOverlay();
    setPreviewStatus("", false);
  }

  function setPreviewStatus(text, isWarn) {
    const el = $("daily-preview-status");
    if (!el) return;
    el.hidden = !text;
    el.textContent = text;
    el.className = isWarn ? "prts-amber-text" : "prts-empty-note";
  }

  async function onFrameCaptured(frame, method, explicitTrace) {
    if (!bridge || !frame?.frame_id) return;
    const isAutoFollow = method === "trace.autofollow";
    const modeLabel = isAutoFollow
      ? "实时追踪"
      : method === "trace.frame"
        ? "识别帧"
        : method === "core.screenshot"
          ? "控制权 core"
          : "只读 observe";
    const monitorTag = isAutoFollow
      ? `PRTS // LIVE TRACE · ${explicitTrace?.node || "NODE"}`
      : "PRTS // LIVE FEED";
    try {
      const info = await bridge.rpc("frame.get", { frame_id: frame.frame_id, delivery: "base64" });
      if (!info?.bytes_base64) {
        setPreviewStatus("帧已保存，但 daemon 未返回 base64 图像数据。", true);
        return;
      }
      const fw = info.width || frame.width || 1280;
      const fh = info.height || frame.height || 720;
      const dets = window.MaaVisionHud.extractVisionDetectionsForFrame(info.frame_id || frame.frame_id, explicitTrace, fw, fh);
      applyPreviewFrame({ frame_id: info.frame_id || frame.frame_id, width: fw, height: fh }, modeLabel, info.bytes_base64, dets, monitorTag);
    } catch (e) {
      setPreviewStatus(`预览加载失败：${bridge.errText(e)}`, true);
    }
  }

  function setAutoFollowEnabled(enabled) {
    autoFollowEnabled = !!enabled;
    saveBoolPref("maa.autoFollow", autoFollowEnabled);
    const chk = $("daily-toggle-autofollow");
    if (chk) chk.checked = autoFollowEnabled;
    if (!autoFollowEnabled) lastAutoFollowAt = 0;
  }

  function onTraceIngested(trace) {
    if (!autoFollowEnabled || !bridge || !trace) return;
    if (bridge.state?.daemon?.connected === false) return;
    const frameId = trace.frame_id || trace.stages?.pre_frame_id || null;
    if (!frameId || previewPending || autoFollowInFlight) return;
    const now = Date.now();
    if (now - lastAutoFollowAt < 900) return;
    lastAutoFollowAt = now;
    autoFollowInFlight = true;
    Promise.resolve(onFrameCaptured({ frame_id: frameId }, "trace.autofollow", trace))
      .catch(() => {})
      .finally(() => { autoFollowInFlight = false; });
  }

  async function capturePreview() {
    if (!bridge || previewPending || bridge.state.busy) return;
    const writer = bridge.canWrite();
    const method = writer ? "core.screenshot" : "observe.screenshot";
    previewPending = true;
    syncPreviewControls();
    setPreviewStatus(writer ? "正在抓取画面并加载预览…" : "正在只读抓取画面（不点击游戏）…", false);
    try {
      const frame = await bridge.rpc(method, {});
      if (frame?.frame_id) await onFrameCaptured(frame, method);
    } catch (e) {
      const msg = String(e?.message ?? e);
      if (msg.includes("observe_rate_limited") || msg.includes("过于频繁")) {
        setPreviewStatus("只读抓帧冷却中（限流 2 秒），请稍候再试。", true);
      } else {
        setPreviewStatus(`抓帧未完成：${bridge.errText(e)}`, true);
      }
    } finally {
      previewPending = false;
      syncPreviewControls();
      void bridge.pollCoreNow();
    }
  }

  async function loadLatestTraceFrame() {
    if (!bridge || previewPending) return;
    const t = window.MaaVisionHud.findLatestTraceWithVision();
    if (!t?.frame_id) {
      setPreviewStatus("暂无带识别坐标的 NodeTrace 帧。", true);
      return;
    }
    previewPending = true;
    syncPreviewControls();
    setPreviewStatus(`正在只读加载 ${t.node} (${t.frame_id})…`, false);
    try {
      await onFrameCaptured({ frame_id: t.frame_id }, "trace.frame", t);
    } finally {
      previewPending = false;
      syncPreviewControls();
    }
  }

  function openLightbox(dataUrl, metaText, detections, dims) {
    const dlg = $("frame-lightbox");
    const img = $("lightbox-img");
    const meta = $("lightbox-meta");
    if (!dlg || !img) return;
    lightboxReturnFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const dets = Array.isArray(detections) ? detections : [];
    window.MaaVisionHud.setActiveLightboxIdx(window.MaaVisionHud.defaultLightboxDetIndex(dets));
    lightboxData = { width: dims?.width || previewData?.width || 1280, height: dims?.height || previewData?.height || 720, detections: dets };
    img.src = dataUrl;
    if (meta) meta.textContent = metaText || "FRAME";
    if (!dlg.open) dlg.showModal();
    if (img.complete && img.naturalWidth > 0) {
      if (!dims?.width) lightboxData.width = img.naturalWidth;
      if (!dims?.height) lightboxData.height = img.naturalHeight;
      requestAnimationFrame(() => window.MaaVisionHud.refreshLightboxOverlay());
    } else {
      img.onload = () => {
        if (!dims?.width && img.naturalWidth > 0) lightboxData.width = img.naturalWidth;
        if (!dims?.height && img.naturalHeight > 0) lightboxData.height = img.naturalHeight;
        window.MaaVisionHud.refreshLightboxOverlay();
      };
    }
    $("lightbox-close")?.focus({ preventScroll: true });
  }

  async function previewFrameById(frameId, metaLabel, explicitTrace) {
    if (!bridge || !frameId) return;
    try {
      const info = await bridge.rpc("frame.get", { frame_id: frameId, delivery: "base64" });
      if (!info?.bytes_base64) {
        bridge.toast("daemon 未返回该帧的图像数据", "warn");
        return;
      }
      const fw = info.width || 1280;
      const fh = info.height || 720;
      const dets = window.MaaVisionHud.extractVisionDetectionsForFrame(frameId, explicitTrace || null, fw, fh);
      openLightbox(`data:image/png;base64,${info.bytes_base64}`, `${metaLabel || frameId} · ${fw}×${fh}`, dets, { width: fw, height: fh });
    } catch (e) {
      bridge.toast(`读取帧预览失败：${bridge.errText(e)}`, "err");
    }
  }

  function bindEvents() {
    $("daily-conn-provider")?.addEventListener("change", (e) => {
      const legacy = $("conn-provider");
      if (legacy) { legacy.value = e.target.value; legacy.dispatchEvent(new Event("change", { bubbles: true })); }
      window.MaaDailyButler.syncConnBar();
    });
    $("daily-conn-target")?.addEventListener("input", (e) => {
      const dst = ($("conn-provider")?.value || "adb") === "pc_window" ? $("pc-window-target") : $("serial");
      if (dst) dst.value = e.target.value;
      bridge.saveInputs();
    });
    $("daily-conn-picker")?.addEventListener("change", (e) => {
      const legacy = $("pc-window-picker");
      if (legacy) { legacy.value = e.target.value; legacy.dispatchEvent(new Event("change", { bubbles: true })); }
      if ($("daily-conn-target") && e.target.value) $("daily-conn-target").value = e.target.value;
    });

    async function ensureGuiLeaseThenClick(legacyBtnId) {
      if (!bridge) return;
      if (bridge.canWrite()) { $(legacyBtnId)?.click(); return; }
      const a = bridge.state.authority;
      if (a?.owner && a.owner !== "gui") {
        bridge.toast?.(`控制权由 ${bridge.OWNER_LABELS?.[a.owner] || a.owner} 持有，请先在右下角「战况与授权」手动接管`, "warn");
        return;
      }
      if (a?.closed) { bridge.toast?.("daemon 正在关闭，无法执行操作", "warn"); return; }
      await bridge.takeControl?.();
      const targetBtn = $(legacyBtnId);
      if (bridge.canWrite() && targetBtn && !targetBtn.disabled) targetBtn.click();
    }

    $("daily-btn-refresh-win")?.addEventListener("click", () => $("btn-refresh-windows")?.click());
    $("daily-btn-connect")?.addEventListener("click", () => void ensureGuiLeaseThenClick("btn-connect"));
    $("daily-btn-disconnect")?.addEventListener("click", () => void ensureGuiLeaseThenClick("btn-disconnect"));
    $("daily-btn-probe")?.addEventListener("click", () => $("btn-probe")?.click());
    $("daily-btn-replay-splash")?.addEventListener("click", () => window.MaaSplash.playSplash(true));
    $("daily-btn-lease")?.addEventListener("click", (e) => {
      if (e.currentTarget.dataset.mode === "release") $("release-control")?.click();
      else $("take-control")?.click();
    });

    document.querySelectorAll("button[data-daily-preset]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const list = PRESETS[btn.dataset.dailyPreset];
        if (!list) return;
        selected.clear();
        for (const t of list) { if (isImplemented(t)) selected.add(t); }
        renderTaskList();
        window.MaaDailyPreflight.syncRunBannerAndActions();
        bridge.toast(`已应用预设：${btn.textContent}`, "ok");
      });
    });

    $("daily-btn-save-preset")?.addEventListener("click", () => openPresetBar());
    $("daily-preset-confirm")?.addEventListener("click", () => confirmSaveCustomPreset());
    $("daily-preset-cancel")?.addEventListener("click", () => closePresetBar());
    $("daily-preset-name")?.addEventListener("keydown", (e) => {
      if (e.key === "Enter") { e.preventDefault(); confirmSaveCustomPreset(); }
      else if (e.key === "Escape") { e.preventDefault(); closePresetBar(); }
    });
    $("daily-custom-presets")?.addEventListener("click", (e) => {
      const delBtn = e.target.closest("button[data-preset-delete]");
      if (delBtn) {
        e.stopPropagation();
        window.MaaDailyPresets?.deleteCustomPreset?.(delBtn.dataset.presetDelete);
        renderCustomPresets();
        bridge.toast("已删除自定义方案", "ok");
        return;
      }
      const applyBtn = e.target.closest("button[data-custom-preset]");
      if (applyBtn) applyCustomPresetById(applyBtn.dataset.customPreset);
    });

    $("daily-task-list")?.addEventListener("click", (e) => {
      const jumpBtn = e.target.closest("button[data-jump-run]");
      if (jumpBtn) {
        e.preventDefault();
        e.stopPropagation();
        bridge?.openTraceForRun?.(jumpBtn.dataset.jumpRun || null);
        return;
      }
      const chipBtn = e.target.closest("button[data-stage-pick]");
      if (chipBtn && !chipBtn.disabled) {
        e.preventDefault();
        e.stopPropagation();
        const code = chipBtn.dataset.stagePick;
        const stageInput = $("daily-gf-stage");
        if (stageInput) { stageInput.value = code; syncFightInputsToLegacy(stageInput); }
        else if ($("gf-stage-code")) $("gf-stage-code").value = code;
        syncStageChipActive(code);
        persistFightPrefs();
        return;
      }
      window.MaaDailyInfrast.handleClick(e);
    });

    $("daily-task-list")?.addEventListener("change", (e) => {
      const box = e.target.closest("input[data-daily-task]");
      if (box) {
        if (box.checked) selected.add(box.dataset.dailyTask);
        else selected.delete(box.dataset.dailyTask);
        renderTaskList();
        window.MaaDailyPreflight.syncRunBannerAndActions();
        return;
      }
      if (e.target.id === "daily-gf-auto") { syncFightInputsToLegacy(e.target); persistFightPrefs(); return; }
      window.MaaDailyInfrast.handleChange(e);
    });
    $("daily-task-list")?.addEventListener("input", (e) => {
      if (["daily-gf-stage", "daily-gf-runs", "daily-gf-min-sanity"].includes(e.target.id)) {
        syncFightInputsToLegacy(e.target);
        if (e.target.id === "daily-gf-stage") syncStageChipActive(e.target.value);
        persistFightPrefs();
        return;
      }
      window.MaaDailyInfrast.handleInput(e);
    });

    window.MaaDailyButler.bindEvents();
    window.MaaDailyPreflight.bindEvents();

    $("daily-btn-capture")?.addEventListener("click", () => void capturePreview());
    $("daily-btn-load-trace-frame")?.addEventListener("click", () => void loadLatestTraceFrame());

    const dailyAutoFollowChk = $("daily-toggle-autofollow");
    if (dailyAutoFollowChk) {
      dailyAutoFollowChk.checked = autoFollowEnabled;
      dailyAutoFollowChk.addEventListener("change", () => setAutoFollowEnabled(dailyAutoFollowChk.checked));
    }
    const dailyHudChk = $("daily-toggle-vision-hud");
    const lbHudChk = $("lightbox-toggle-vision-hud");
    if (dailyHudChk) { dailyHudChk.checked = visionHudEnabled; dailyHudChk.addEventListener("change", () => window.MaaVisionHud.setVisionHudEnabled(dailyHudChk.checked)); }
    if (lbHudChk) { lbHudChk.checked = visionHudEnabled; lbHudChk.addEventListener("change", () => window.MaaVisionHud.setVisionHudEnabled(lbHudChk.checked)); }

    $("daily-preview-stage")?.addEventListener("click", () => {
      if (previewData?.dataUrl) openLightbox(previewData.dataUrl, `${previewData.frameId} · ${previewData.width}×${previewData.height}`, previewData.detections, { width: previewData.width, height: previewData.height });
    });
    $("daily-preview-stage")?.addEventListener("keydown", (e) => {
      if ((e.key === "Enter" || e.key === " ") && previewData?.dataUrl) {
        e.preventDefault();
        openLightbox(previewData.dataUrl, `${previewData.frameId} · ${previewData.width}×${previewData.height}`, previewData.detections, { width: previewData.width, height: previewData.height });
      }
    });

    $("prts-splash-skip")?.addEventListener("click", () => window.MaaSplash.skipSplash());
    window.addEventListener("keydown", (e) => {
      if (!window.MaaSplash?.isActive?.()) return;
      if (e.key === "Escape" || e.key === " " || e.key === "Enter") { e.preventDefault(); window.MaaSplash.skipSplash(); }
    });

    const vstrip = $("daily-vision-strip");
    if (vstrip) {
      vstrip.addEventListener("mouseover", (e) => {
        const row = e.target.closest("[data-det-idx]");
        window.MaaVisionHud.setActiveMonitorDet(row ? row.dataset.detIdx : null);
      });
      vstrip.addEventListener("mouseleave", () => window.MaaVisionHud.setActiveMonitorDet(null));
    }

    const lbDlg = $("frame-lightbox");
    const lbDetList = $("lightbox-det-list");
    if (lbDetList) {
      lbDetList.addEventListener("mouseover", (e) => { const row = e.target.closest("[data-det-idx]"); if (row) window.MaaVisionHud.setActiveLightboxDet(row.dataset.detIdx); });
      lbDetList.addEventListener("click", (e) => { const row = e.target.closest("[data-det-idx]"); if (row) window.MaaVisionHud.setActiveLightboxDet(row.dataset.detIdx); });
      lbDetList.addEventListener("keydown", (e) => {
        if (e.key === "Enter" || e.key === " ") {
          const row = e.target.closest("[data-det-idx]");
          if (row) { e.preventDefault(); window.MaaVisionHud.setActiveLightboxDet(row.dataset.detIdx); }
        }
      });
    }
    $("lightbox-close")?.addEventListener("click", () => lbDlg?.close());
    lbDlg?.addEventListener("click", (e) => { if (e.target === lbDlg) lbDlg.close(); });
    lbDlg?.addEventListener("keydown", (e) => {
      if (e.key !== "Tab") return;
      const focusables = Array.from(lbDlg.querySelectorAll('button:not(:disabled), input:not(:disabled), [tabindex]:not([tabindex="-1"])'));
      if (!focusables.length) return;
      const first = focusables[0];
      const last = focusables[focusables.length - 1];
      if (e.shiftKey && document.activeElement === first) { e.preventDefault(); last.focus(); }
      else if (!e.shiftKey && document.activeElement === last) { e.preventDefault(); first.focus(); }
      else if (!lbDlg.contains(document.activeElement)) { e.preventDefault(); first.focus(); }
    });
    lbDlg?.addEventListener("close", () => {
      lightboxData = null;
      window.MaaVisionHud.refreshLightboxOverlay();
      const target = lightboxReturnFocus;
      lightboxReturnFocus = null;
      if (target && document.contains(target)) target.focus({ preventScroll: true });
    });

    window.addEventListener("keydown", () => { lastInputWasKeyboard = true; }, true);
    window.addEventListener("pointerdown", () => {
      lastInputWasKeyboard = false;
      if (!state3d.focused) { state3d.focused = true; applyPerspectiveTransforms(false); }
    }, { capture: true, passive: true });
    document.addEventListener("mouseenter", () => {
      if (document.hasFocus() && !state3d.focused) { state3d.focused = true; applyPerspectiveTransforms(true); }
    });
    window.addEventListener("focus", () => { state3d.focused = true; applyPerspectiveTransforms(true); });
    window.addEventListener("blur", () => { state3d.focused = false; applyPerspectiveTransforms(true); });
    document.addEventListener("visibilitychange", () => { state3d.hidden = !!document.hidden; applyPerspectiveTransforms(true); });
    window.addEventListener("resize", () => {
      applyPerspectiveTransforms(false);
      window.MaaOrbitEngine?.refitOrbitCurvesOnResize?.();
      window.MaaVisionHud.refreshPreviewOverlay();
      window.MaaVisionHud.refreshLightboxOverlay();
    });
    if (typeof ResizeObserver === "function") {
      if ($("daily-preview-stage")) {
        previewResizeObserver = new ResizeObserver(() => window.MaaVisionHud.refreshPreviewOverlay());
        previewResizeObserver.observe($("daily-preview-stage"));
      }
      if ($("lightbox-frame-wrap")) {
        lightboxResizeObserver = new ResizeObserver(() => window.MaaVisionHud.refreshLightboxOverlay());
        lightboxResizeObserver.observe($("lightbox-frame-wrap"));
      }
    }
    reducedMotionQuery.addEventListener?.("change", (ev) => {
      state3d.reducedMotion = !!ev.matches;
      applyPerspectiveTransforms(false);
    });
  }

  function sync() {
    if (!initialized || !bridge) return;
    hydrateSelectionFromCatalog();
    const daemonOk = !!bridge.state.daemon?.connected;
    const runActive = ["running", "paused", "connecting"].includes(bridge.state.status?.state || "");
    const sig = `${daemonOk}|${runActive}`;
    if (sig !== lastTaskListSig) { lastTaskListSig = sig; renderTaskList(); }
    else window.MaaDailyButler.syncTaskCardTelemetry();
    if (window.MaaSplash?.isActive?.()) window.MaaSplash.updateSplashTelemetry();
    window.MaaDailyButler.syncConnBar();
    window.MaaDailyPreflight.syncRunBannerAndActions();
    window.MaaDailyButler.syncStatusAndGrants();
    syncPreviewControls();
    window.MaaDailyButler.syncAutoDrawer();
    window.MaaDailyButler.checkStandaloneDebrief();
    window.MaaDailyProfiles?.sync?.();
    void window.MaaDailyPreflight.tickSession();
  }

  function init(desktopBridge) {
    if (initialized) return;
    bridge = desktopBridge;
    initialized = true;
    window.MaaDailyInfrast.init({ getBridge: () => bridge, esc, renderTaskList });
    window.MaaDailyButler.init({
      getBridge: () => bridge,
      esc,
      getTasks: () => DAILY_TASKS,
      loadBoolPref,
      saveBoolPref,
      isReducedMotion: () => state3d.reducedMotion,
      isFocused: () => state3d.focused,
      isHidden: () => state3d.hidden,
    });
    window.MaaDailyPreflight.init({
      getBridge: () => bridge,
      esc,
      getTasks: () => DAILY_TASKS,
      getSelected: () => selected,
      isImplemented,
      readFightRuns,
      readTaskParams,
      syncTaskCardTelemetry: () => window.MaaDailyButler.syncTaskCardTelemetry(),
      setRunning3d,
      wasLastInputKeyboard: () => lastInputWasKeyboard,
      onSync: sync,
    });
    window.MaaDailyProfiles?.init?.({
      getBridge: () => bridge,
      esc,
      onSync: sync,
    });
    const savedFight = window.MaaDailyPresets?.loadFightPrefs?.();
    if (savedFight) applyFightPrefsToLegacy(savedFight);
    bindEvents();
    renderCustomPresets();
    renderTaskList();
    const trayOn = loadBoolPref("maa.closeToTray", false);
    if ($("daily-tray-close-min")) $("daily-tray-close-min").checked = trayOn;
    void bridge?.setCloseToTray?.(trayOn);
    sync();
    window.MaaDailyButler.startCountdownTimer();
    applyPerspectiveTransforms(false);
    window.MaaSplash?.playSplash?.(false);
    window.MaaOrbitEngine?.initSeedIfEmpty?.();
  }

  function setLivePreviewState(hasImage, dataUrl, metaText, detections, dims) {
    const img = $("daily-preview-img");
    const ph = $("daily-preview-placeholder");
    const stage = $("daily-preview-stage");
    const tag = $("daily-monitor-tag");
    if (hasImage && dataUrl) {
      const fw = dims?.width || 1280;
      const fh = dims?.height || 720;
      previewData = { frameId: metaText || "fixture", width: fw, height: fh, ts: "--:--:--", mode: "识别帧", dataUrl, detections: Array.isArray(detections) ? detections : [] };
      if (img) { img.src = dataUrl; img.hidden = false; }
      if (ph) ph.hidden = true;
      if (stage) stage.classList.add("has-image");
      if (tag) tag.textContent = "PRTS // LIVE FEED";
      if ($("daily-preview-id")) $("daily-preview-id").textContent = `帧号：${previewData.frameId}`;
      if ($("daily-preview-dim")) $("daily-preview-dim").textContent = `${fw}×${fh}`;
      if ($("daily-preview-mode")) $("daily-preview-mode").textContent = "目标锁定测试";
      state3d.hasLiveImage = true;
    } else {
      previewData = null;
      if (img) { img.removeAttribute("src"); img.hidden = true; }
      if (ph) ph.hidden = false;
      if (stage) stage.classList.remove("has-image");
      if (tag) tag.textContent = "PRTS // STANDBY";
      state3d.hasLiveImage = false;
    }
    applyPerspectiveTransforms(true);
    window.MaaVisionHud.refreshPreviewOverlay();
  }

  function getDepthState() {
    return {
      targetX: state3d.targetX,
      targetY: state3d.targetY,
      clientX: state3d.clientX,
      clientY: state3d.clientY,
      previewOverride: state3d.previewOverride,
      mass: {
        far: { ...state3d.mass.far },
        optics: { ...state3d.mass.optics },
        base: { ...state3d.mass.base },
        sheen: { ...state3d.mass.sheen },
        fore: { ...state3d.mass.fore },
      },
    };
  }

  function seedDepthState(snap) {
    if (!snap) return;
    if (state3d.rafId) { cancelAnimationFrame(state3d.rafId); state3d.rafId = 0; }
    state3d.targetX = Number(snap.targetX) || 0;
    state3d.targetY = Number(snap.targetY) || 0;
    state3d.clientX = Number(snap.clientX) || 640;
    state3d.clientY = Number(snap.clientY) || 420;
    state3d.previewOverride = !!snap.previewOverride;
    if (snap.mass) {
      for (const k of ["far", "optics", "base", "sheen", "fore"]) {
        if (snap.mass[k]) state3d.mass[k] = { x: Number(snap.mass[k].x) || 0, y: Number(snap.mass[k].y) || 0 };
      }
    }
    state3d.focused = typeof document.hasFocus === "function" ? document.hasFocus() : true;
    lastGlobalFlatten = false;
    lastRightFlatten = state3d.hasLiveImage;
    applyPerspectiveTransforms(false);
  }

  window.MaaDailyUI = {
    init,
    sync,
    getDepthState,
    seedDepthState,
    syncBgOrbitPhase: (targetMode) => window.MaaOrbitEngine?.syncBgOrbitPhase?.(targetMode),
    getCurrentOrbitMeta: () => window.MaaOrbitEngine?.getCurrentOrbitMeta?.() ?? null,
    onFrameCaptured,
    onTraceIngested,
    setAutoFollowEnabled,
    previewFrameById,
    setLivePreviewState,
    setDepthPreviewOffset,
    setGrantsFixture: (grants, remainingMap) => window.MaaDailyButler?.setGrantsFixture?.(grants, remainingMap),
    showDebriefFixture: (data) => window.MaaDailyButler?.showDebriefFixture?.(data),
    setVisionHudEnabled: (on) => window.MaaVisionHud?.setVisionHudEnabled?.(on),
    applyPerspectiveTransforms,
    openLightbox,
    setActiveLightboxDet: (idx) => window.MaaVisionHud?.setActiveLightboxDet?.(idx),
    openPreflightDialog: () => window.MaaDailyPreflight?.openPreflightDialog?.(),
    playSplash: (force, seedOverride) => window.MaaSplash?.playSplash?.(force, seedOverride),
    previewSplashFixture: (seedStr, stepIdx) => window.MaaSplash?.previewSplashFixture?.(seedStr, stepIdx) ?? null,
    skipSplash: () => window.MaaSplash?.skipSplash?.(),
  };
})();
