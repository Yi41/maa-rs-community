// maa-desktop Phase 1 — PRTS Daily Home, 6-Layer Holographic Deck, Access Splash,
// Live Vision Target-Lock HUD, TTL Decay Safety Gates, Post-Op Debrief & Preflight Modal.
// Pure classic JS (no build step). All security/authority enforcement stays in maad and Rust.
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
      params: () => buildInfrastShiftParams(),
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
  let elapsedTimer = null;
  let previewData = null; // { frameId, width, height, ts, mode, dataUrl, detections }
  let lightboxData = null; // { width, height, detections }
  let previewPending = false;
  let preflightState = null;
  let activeSession = null; // { remainingTaskIds, totalTasks, completedCount, issuedGrantIds, autoRevoke, leaseEpoch, activeRunId, runIds, preSanity, startedAt, advancing }
  let lastInputWasKeyboard = false;
  let lightboxReturnFocus = null;
  let pointerListenerAttached = false;
  let lastGlobalFlatten = null;
  let lastRightFlatten = null;

  // TTL decay & extinguish state
  const grantCache = new Map(); // id -> { grant, initialCount, totalTtlMs }
  const extinguishingGrants = new Map(); // id -> { grant, initialCount, totalTtlMs, until }
  let grantDecayTimer = null;
  let fixtureGrants = null; // null | { grants, remainingMap }

  // Debrief state
  let currentDebrief = null;
  let lastStandaloneDebriefKey = null;

  // Vision HUD observer & live trace auto-follow
  let visionHudEnabled = loadBoolPref("maa.visionHud", true);
  let autoFollowEnabled = loadBoolPref("maa.autoFollow", true);
  let lastAutoFollowAt = 0;
  let autoFollowInFlight = false;
  let previewResizeObserver = null;
  let lightboxResizeObserver = null;

  // Unattended drawer dirty guard, multi-slot schedule drafts & per-run start clock
  const INFRAST_PREFS_KEY = "maa.infrastShiftPrefs";
  const DAILY_AUTO_IDS = [
    "daily-auto-reconnect",
    "daily-auto-notify",
    "daily-auto-webhook",
  ];
  let dailyAutoDirty = false;
  let dailyScheduleDraft = [];
  let countdownTimer = null;
  let infrastPreviewData = null;
  let infrastPreviewError = "";
  let infrastPreviewPending = false;
  let infrastPrefs = loadInfrastPrefs();
  const runStartTimes = new Map();
  let lastActivitySig = "";

  function defaultInfrastPrefs() {
    return {
      layout: "auto",
      schedule: null,
      scheduleFileName: "",
      shiftMode: "auto",
      moraleThreshold: 12,
      dormFullMorale: 24,
      useDrones: false,
      droneKind: "manufacturing",
      droneIndex: 1,
      droneOrder: "post",
      droneMin: 10,
      droneMaxSpend: 200,
    };
  }

  function loadInfrastPrefs() {
    try {
      const raw = localStorage.getItem(INFRAST_PREFS_KEY);
      if (!raw) return defaultInfrastPrefs();
      const parsed = JSON.parse(raw);
      return { ...defaultInfrastPrefs(), ...(parsed && typeof parsed === "object" ? parsed : {}) };
    } catch (_) {
      return defaultInfrastPrefs();
    }
  }

  function saveInfrastPrefs() {
    try {
      localStorage.setItem(INFRAST_PREFS_KEY, JSON.stringify(infrastPrefs));
    } catch (_) {
      // ignore storage quota errors
    }
  }

  function buildInfrastShiftParams() {
    const out = {};
    const p = infrastPrefs || defaultInfrastPrefs();
    if (p.layout && p.layout !== "auto") {
      out.layout = p.layout;
    }
    const morale = Number(p.moraleThreshold);
    const dormFull = Number(p.dormFullMorale);
    const cfg = {
      morale_threshold: Number.isFinite(morale) ? Math.max(0, Math.min(24, morale)) : 12,
      dorm_full_morale: Number.isFinite(dormFull) ? Math.max(0, Math.min(24, dormFull)) : 24,
    };
    if (cfg.morale_threshold > cfg.dorm_full_morale) {
      cfg.dorm_full_morale = cfg.morale_threshold;
    }
    if (p.useDrones) {
      const minD = Math.max(0, Math.min(200, Math.round(Number(p.droneMin) || 0)));
      const maxS = Math.max(1, Math.min(200, Math.round(Number(p.droneMaxSpend) || 200)));
      const rIdx = Math.max(1, Math.min(5, Math.round(Number(p.droneIndex) || 1)));
      cfg.drone_policy = {
        mode: "accelerate_room",
        kind: p.droneKind === "trading" ? "trading" : "manufacturing",
        room_index: rIdx,
        min_drones: minD,
        max_spend: maxS,
        pre_shift: p.droneOrder === "pre",
      };
      out.use_drones = true;
      out.drone_min = minD;
      out.drone_max_spend = maxS;
    } else {
      out.use_drones = false;
    }
    out.config = cfg;
    if (p.schedule && typeof p.schedule === "object") {
      out.schedule = p.schedule;
      if (p.shiftMode === "auto" || p.shiftMode === "" || p.shiftMode == null) {
        out.auto_rotate = true;
      } else {
        const idx = Number(p.shiftMode);
        if (Number.isInteger(idx) && idx >= 0) {
          out.shift_index = idx;
          out.auto_rotate = false;
        }
      }
    }
    return out;
  }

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

    for (const el of [
      planeFar,
      planeOptics,
      ...leftBases,
      ...leftSheens,
      foreCorners,
      vernierX,
      vernierY,
      vernierY2,
    ]) {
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
      for (const el of [...leftBases, ...rightBases]) {
        el.style.transform = "translate3d(0px, 0px, 0px)";
      }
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
      if (coordsEl) {
        coordsEl.textContent = state3d.running ? "SIGHT // RUNNING" : "SIGHT // LOCKED";
      }
    } else {
      const { far, optics, base, sheen, fore } = state3d.mass;

      // Single pinhole camera model with subpixel continuity across all moving planes:
      // L1 (Z = -3) heavy background -> L2 (Z = -2) optics -> L3 (Z = -1) hollow shadow tray
      // -> L4 (Z = 0) stationary glass panel -> L5 (Z = +1) glass specular sheen -> L6 (Z = +2) foreglass HUD
      if (planeFar) {
        planeFar.style.transform = `translate3d(${(-far.x * 16).toFixed(2)}px, ${(-far.y * 9).toFixed(2)}px, 0px)`;
      }
      if (planeOptics) {
        planeOptics.style.transform = `translate3d(${(-optics.x * 10).toFixed(2)}px, ${(-optics.y * 5.5).toFixed(2)}px, 0px)`;
      }
      for (const el of leftBases) {
        el.style.transform = `translate3d(${(-base.x * 4).toFixed(2)}px, ${(-base.y * 2.5).toFixed(2)}px, 0px)`;
      }
      for (const el of rightBases) {
        el.style.transform = rightFlat
          ? "translate3d(0px, 0px, 0px)"
          : `translate3d(${(-base.x * 4).toFixed(2)}px, ${(-base.y * 2.5).toFixed(2)}px, 0px)`;
      }
      for (const el of leftSheens) {
        el.classList.remove("is-sheen-off");
        el.style.transform = `translate3d(${(sheen.x * 18).toFixed(2)}px, ${(sheen.y * 8).toFixed(2)}px, 0px)`;
      }
      for (const el of rightSheens) {
        el.classList.toggle("is-sheen-off", rightFlat);
        el.style.transform = rightFlat
          ? "translate3d(0px, 0px, 0px)"
          : `translate3d(${(sheen.x * 18).toFixed(2)}px, ${(sheen.y * 8).toFixed(2)}px, 0px)`;
      }
      if (foreCorners) {
        foreCorners.style.transform = `translate3d(${(fore.x * 6).toFixed(2)}px, ${(fore.y * 3.5).toFixed(2)}px, 0px)`;
      }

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
        // Unified direction with left rail (dimmer secondary witness tick)
        const th2 = Math.max(0, railRight.clientHeight - 24);
        const ry2 = Math.max(0, Math.min(th2, ((fore.y + 1) * 0.5) * th2));
        vernierY2.style.opacity = "0.55";
        vernierY2.style.transform = `translate3d(0px, ${ry2.toFixed(2)}px, 0px)`;
      }
      if (coordsEl) {
        coordsEl.textContent = `SIGHT // X ${pad4(state3d.clientX)} · Y ${pad4(state3d.clientY)} · Z+2`;
      }
    }

    syncPointerParallaxListener();
    syncGrantDecayTimer();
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
    if (moving) {
      state3d.rafId = requestAnimationFrame(stepParallaxFrame);
    }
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
    if (!state3d.rafId) {
      state3d.rafId = requestAnimationFrame(stepParallaxFrame);
    }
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

  // ---------------------------------------------------------------- TTL decay & extinguish safety gates
  function formatCountdown(ms) {
    const total = Math.max(0, Math.ceil(ms / 1000));
    const m = String(Math.floor(total / 60)).padStart(2, "0");
    const s = String(total % 60).padStart(2, "0");
    return `${m}:${s}`;
  }

  function syncGrantDecayTimer() {
    const src = fixtureGrants ? fixtureGrants.grants : (bridge?.state?.status?.policy?.grants || []).filter((g) => !g.revoked);
    const hasTtl = src.some((g) => !!g.expires_at);
    const hasExtinguish = extinguishingGrants.size > 0;
    const need = (hasTtl || hasExtinguish) && state3d.focused && !state3d.hidden;
    if (need && !grantDecayTimer) {
      grantDecayTimer = setInterval(() => renderGrantsOnly(), 1000);
    } else if (!need && grantDecayTimer) {
      clearInterval(grantDecayTimer);
      grantDecayTimer = null;
    }
  }

  function renderGrantsOnly() {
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

    if (!rows.length) {
      grantsEl.innerHTML = `<li class="prts-empty-note">当前无活动临时授权</li>`;
    } else {
      grantsEl.innerHTML = rows.join("");
    }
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
    if (!bridge || activeSession) return;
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

  // ---------------------------------------------------------------- existing helpers & task checklist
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
    if (def.isFight) {
      return bridge.buildGenericFightParams(false);
    }
    return def.params();
  }

  function formatTaskParamSummary(type, params) {
    if (type === "GenericFight" && params) {
      const autoText = params.require_auto_deploy ? "强制代理" : "不强制代理";
      return `${params.stage_code || "?"} × ${params.max_runs ?? 1} · 保留≥${params.min_remaining_sanity ?? 0} · ${autoText} · 不碎石不吃药`;
    }
    if (type === "InfrastShift" && params) {
      const parts = [];
      if (params.schedule?.title) {
        const sh = Number.isInteger(params.shift_index) ? `班次#${params.shift_index + 1}` : "自动轮换";
        parts.push(`${params.schedule.title} (${sh})`);
      }
      if (params.layout) parts.push(`${params.layout}布局`);
      if (params.config?.morale_threshold != null) parts.push(`心情≥${params.config.morale_threshold}`);
      if (params.use_drones && params.config?.drone_policy?.room_index) {
        const k = params.config.drone_policy.kind === "trading" ? "贸易" : "制造";
        parts.push(`无人机:${k}${params.config.drone_policy.room_index}`);
      } else {
        parts.push("禁用无人机");
      }
      return parts.join(" · ");
    }
    if (type === "RecruitAuto") return "自动收满+09:00派遣普通标签";
    if (type === "MallAuto") return "领每日信用+白名单多件 ≤200/500";
    if (type === "Annihilation") return "优先全权委托·无卡跳过";
    if (type === "StartUp") return "start_game_enabled=false";
    return "默认安全参数";
  }

  function renderInfrastPreviewSummaryHtml(data, compact) {
    if (!data) return "";
    const meta = data.schedule;
    const headerTitle = meta
      ? `${meta.title || "已导入排班"} · ${meta.shift_name} (${meta.shift_index + 1}/${meta.shift_count} · ${meta.selection_reason})`
      : `默认动态换班 · ${data.layout} 布局`;
    const droneText = data.drone_plan?.enabled
      ? `${data.drone_plan.room_id || data.drone_plan.kind || "—"} (${data.drone_plan.order || "post"} · 预计 ${data.drone_plan.planned_amount ?? "—"})`
      : "未启用";
    const warnHtml = (data.warnings || []).length
      ? `<div class="prts-amber-text">${(data.warnings || []).map((w) => `⚠ ${esc(w)}`).join("<br>")}</div>`
      : "";
    const modeLabel = data.observation_mode === "live_drone_only" ? "实机无人机只读" : data.observation_mode === "caller_snapshot" ? "快照预演" : "离线只读预演";
    if (compact) {
      const changedRooms = (data.rooms || []).filter((r) => r.changed).length;
      return `<div class="prts-infrast-preview-box">
        <div class="prts-infrast-preview-head">
          <span><b>${esc(headerTitle)}</b></span>
          <span class="prts-mono prts-dim">${esc(modeLabel)} · 0 点击 · ${esc(data.plan_digest || "")}</span>
        </div>
        <div class="prts-dim">变更房间 ${changedRooms} 个 · 计划操作 ${data.op_count ?? 0} 步 · 心情阈值 ${data.morale_policy?.threshold ?? 12} · 无人机：${esc(droneText)} · 保护：${esc((data.protected_rooms || []).join(", ") || "training_1")}</div>
        ${warnHtml}
      </div>`;
    }
    const rowsHtml = (data.rooms || [])
      .map((r) => `<tr>
        <td class="prts-mono">${esc(r.room_id)}${r.product ? ` <span class="prts-dim">(${esc(r.product)})</span>` : ""}</td>
        <td>${r.skip ? `<span class="prts-dim">跳过</span>` : esc((r.target_operators || []).join("、") || "—")}</td>
        <td>${(r.evicted_to_dorm || []).length ? `<span class="prts-amber-text">${esc(r.evicted_to_dorm.join("、"))}</span>` : "—"}</td>
      </tr>`)
      .join("");
    return `<div class="prts-infrast-preview-head">
        <span><b>${esc(headerTitle)}</b></span>
        <span class="prts-mono prts-dim">${esc(modeLabel)} · 0 点击 · ${esc(data.plan_digest || "")}</span>
      </div>
      <div class="prts-dim">布局 ${esc(data.layout)} · 操作 ${data.op_count ?? 0} 步 · 心情阈值 ${data.morale_policy?.threshold ?? 12} / 满心情 ${data.morale_policy?.dorm_full_morale ?? 24} · 无人机：${esc(droneText)} · 保护房间：${esc((data.protected_rooms || []).join(", ") || "training_1")}</div>
      ${warnHtml}
      <div class="prts-pf-infrast-table-wrap">
        <table class="prts-pf-infrast-table">
          <thead><tr><th>房间</th><th>目标进驻干员</th><th>移入宿舍</th></tr></thead>
          <tbody>${rowsHtml || `<tr><td colspan="3" class="prts-dim">当前为默认动态排班，连接基建后按实时心情换班。</td></tr>`}</tbody>
        </table>
      </div>`;
  }

  function renderInfrastShiftPanel(disabled) {
    const p = infrastPrefs || defaultInfrastPrefs();
    const sched = p.schedule;
    const plans = Array.isArray(sched?.plans) ? sched.plans : [];
    const shiftOptions = `<option value="auto"${p.shiftMode === "auto" ? " selected" : ""}>自动匹配 / 轮换</option>` +
      plans.map((pl, i) => `<option value="${i}"${String(p.shiftMode) === String(i) ? " selected" : ""}>#${i + 1} ${esc(pl?.name || `班次 ${i + 1}`)}</option>`).join("");
    const metaLine = sched
      ? `已导入：${esc(sched.title || p.scheduleFileName || "社区排班")} · 作者：${esc(sched.author || "—")} · ${plans.length} 班`
      : "未导入社区 JSON（将使用内置默认动态排班；支持一图流 / MAA custom_infrast）";
    const previewHtml = infrastPreviewPending
      ? `<div class="prts-empty-note">正在执行只读预演（零点击）…</div>`
      : infrastPreviewError
        ? `<div class="prts-red-text">预演失败：${esc(infrastPreviewError)}</div>`
        : infrastPreviewData
          ? renderInfrastPreviewSummaryHtml(infrastPreviewData, true)
          : "";
    return `<div class="prts-infrast-params" data-infrast-panel="1">
      <div class="prts-infrast-head">
        <span class="prts-kicker prts-mono">RIIC SCHEDULE &amp; DRONES</span>
        <div class="prts-infrast-head-btns">
          <input type="file" id="daily-infrast-file" accept=".json,application/json" hidden ${disabled ? "disabled" : ""} />
          <button type="button" id="daily-infrast-import-btn" ${disabled ? "disabled" : ""}>导入排班 JSON</button>
          ${sched ? `<button type="button" id="daily-infrast-clear-btn" class="prts-btn-ghost" ${disabled ? "disabled" : ""}>清除</button>` : ""}
          <button type="button" id="daily-infrast-preview-btn" ${disabled || infrastPreviewPending ? "disabled" : ""}>只读预演</button>
        </div>
      </div>
      <div class="prts-infrast-meta">${metaLine}</div>
      <div class="prts-infrast-grid">
        <label class="prts-field">
          <span>布局</span>
          <select id="daily-infrast-layout" ${disabled ? "disabled" : ""}>
            <option value="auto"${p.layout === "auto" ? " selected" : ""}>自动推断</option>
            <option value="243"${p.layout === "243" ? " selected" : ""}>243</option>
            <option value="153"${p.layout === "153" ? " selected" : ""}>153</option>
            <option value="252"${p.layout === "252" ? " selected" : ""}>252</option>
            <option value="333"${p.layout === "333" ? " selected" : ""}>333</option>
          </select>
        </label>
        <label class="prts-field">
          <span>班次</span>
          <select id="daily-infrast-shift" ${disabled || !plans.length ? "disabled" : ""}>${shiftOptions}</select>
        </label>
        <label class="prts-field">
          <span>换下心情阈值</span>
          <input id="daily-infrast-morale" type="number" min="0" max="24" step="0.5" value="${esc(p.moraleThreshold)}" ${disabled ? "disabled" : ""} />
        </label>
        <label class="prts-field">
          <span>出宿舍心情</span>
          <input id="daily-infrast-dorm-full" type="number" min="0" max="24" step="0.5" value="${esc(p.dormFullMorale)}" ${disabled ? "disabled" : ""} />
        </label>
      </div>
      <div class="prts-infrast-drone-row">
        <label class="prts-infrast-drone-check">
          <input id="daily-infrast-use-drones" type="checkbox" ${p.useDrones ? "checked" : ""} ${disabled ? "disabled" : ""} />
          <span>无人机加速</span>
        </label>
        <label class="prts-field">
          <span>设施</span>
          <select id="daily-infrast-drone-kind" ${disabled || !p.useDrones ? "disabled" : ""}>
            <option value="manufacturing"${p.droneKind !== "trading" ? " selected" : ""}>制造站</option>
            <option value="trading"${p.droneKind === "trading" ? " selected" : ""}>贸易站</option>
          </select>
        </label>
        <label class="prts-field">
          <span>站号</span>
          <input id="daily-infrast-drone-index" type="number" min="1" max="5" step="1" value="${esc(p.droneIndex)}" ${disabled || !p.useDrones ? "disabled" : ""} />
        </label>
        <label class="prts-field">
          <span>时机</span>
          <select id="daily-infrast-drone-order" ${disabled || !p.useDrones ? "disabled" : ""}>
            <option value="post"${p.droneOrder !== "pre" ? " selected" : ""}>换班后</option>
            <option value="pre"${p.droneOrder === "pre" ? " selected" : ""}>换班前</option>
          </select>
        </label>
        <label class="prts-field">
          <span>上限</span>
          <input id="daily-infrast-drone-max" type="number" min="1" max="200" step="1" value="${esc(p.droneMaxSpend)}" ${disabled || !p.useDrones ? "disabled" : ""} />
        </label>
      </div>
      ${previewHtml}
    </div>`;
  }

  function hydrateSelectionFromCatalog() {
    const cat = bridge?.state?.catalog || [];
    if (!cat.length || catalogHydrated) return;
    catalogHydrated = true;
    for (const t of [...selected]) {
      if (!cat.some((e) => e.type === t && e.implemented === true)) {
        selected.delete(t);
      }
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
      if (def.safeTag) {
        badges.push(`<span class="prts-badge">${esc(def.safeTag)}</span>`);
      }
      if (def.riskTag) {
        badges.push(`<span class="prts-badge ${def.isHazard ? "is-hazard" : "is-risk"}">${esc(def.riskTag)}</span>`);
      }
      if (def.capability) {
        badges.push(`<span class="prts-badge prts-mono">${esc(def.capability)}</span>`);
      }
      if (daemonOk && !impl) {
        badges.push(`<span class="prts-badge is-error">未实现</span>`);
      }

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

      const infrastPanel = def.isInfrastShift && checked ? renderInfrastShiftPanel(disabled) : "";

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
    syncTaskCardTelemetry();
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

  function renderCustomPresets() {
    const box = $("daily-custom-presets");
    const saveBtn = $("daily-btn-save-preset");
    const api = window.MaaDailyPresets;
    if (!box || !api) return;
    const list = api.loadCustomPresets();
    if (!list.length) {
      box.innerHTML = "";
    } else {
      box.innerHTML = list
        .map((p) => `<span class="prts-custom-preset-chip">
          <button type="button" class="prts-custom-preset-apply" data-custom-preset="${esc(p.id)}" title="应用方案：${esc(p.name)}（${esc(p.tasks.join(" / "))}）">${esc(p.name)}</button>
          <button type="button" class="prts-custom-preset-del" data-preset-delete="${esc(p.id)}" aria-label="删除方案 ${esc(p.name)}" title="删除方案">×</button>
        </span>`)
        .join("");
    }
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
    syncRunBannerAndActions();
    bridge?.toast?.(`已应用方案：${entry.name}`, "ok");
  }

  function getRunStartMs(runId) {
    if (!runId) return Date.now();
    if (runStartTimes.has(runId)) return runStartTimes.get(runId);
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
    if (!bridge) return;
    const st = bridge.state.status?.state || "unknown";
    const curRun = bridge.state.status?.current_run;
    const isRunningState = st === "running" || st === "paused";
    const pendingTasks = (bridge.state.tasks || []).filter((t) => t.state === "pending");

    for (const def of DAILY_TASKS) {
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
        const scoreText = typeof scoreVal === "number" && Number.isFinite(scoreVal)
          ? scoreVal.toFixed(3)
          : "";
        const elapsedText = formatElapsed(Date.now() - getRunStartMs(curRun.run_id));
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
        if (tel.dataset.sig !== "none") {
          tel.dataset.sig = "none";
          tel.innerHTML = "";
        }
      } else {
        if (tel.hidden) tel.hidden = false;
        if (tel.dataset.sig !== sig) {
          tel.dataset.sig = sig;
          tel.innerHTML = html;
        }
      }
    }
  }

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
    if (!bridge) return;
    const a = bridge.state.automation;
    const trayOn = loadBoolPref("maa.closeToTray", false);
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
    if (!bridge?.canWrite?.()) {
      bridge?.toast?.("请先获取 GUI 控制权", "err");
      return;
    }
    const prev = bridge.state.automation || {};
    const currentShiftParams = buildInfrastShiftParams();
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
    const sched = infrastPrefs?.schedule;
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
        ? { ...buildInfrastShiftParams(), shift_index: t.shiftIdx, auto_rotate: false }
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

  async function runInlineInfrastPreview() {
    if (!bridge || infrastPreviewPending) return;
    infrastPreviewPending = true;
    infrastPreviewError = "";
    renderTaskList();
    try {
      const res = await bridge.rpc("infrast.preview_shift", buildInfrastShiftParams());
      infrastPreviewData = res;
    } catch (e) {
      infrastPreviewData = null;
      infrastPreviewError = bridge.errText(e);
    } finally {
      infrastPreviewPending = false;
      renderTaskList();
    }
  }

  function syncFightInputsToLegacy(target) {
    if (target.id === "daily-gf-stage" && $("gf-stage-code")) $("gf-stage-code").value = target.value;
    if (target.id === "daily-gf-runs" && $("gf-max-runs")) $("gf-max-runs").value = target.value;
    if (target.id === "daily-gf-min-sanity" && $("gf-min-sanity")) $("gf-min-sanity").value = target.value;
    if (target.id === "daily-gf-auto" && $("gf-require-auto")) $("gf-require-auto").checked = target.checked;
  }

  function syncConnBar() {
    if (!bridge) return;
    const providerSel = $("daily-conn-provider");
    const targetInput = $("daily-conn-target");
    const picker = $("daily-conn-picker");
    const legacyProvider = $("conn-provider");
    const legacyPicker = $("pc-window-picker");
    const legacyPickerField = $("pc-window-picker-field");
    const isPc = (legacyProvider?.value || "adb") === "pc_window";

    if (providerSel && document.activeElement !== providerSel && legacyProvider) {
      providerSel.value = legacyProvider.value;
    }
    if (targetInput && document.activeElement !== targetInput) {
      if (isPc) {
        targetInput.placeholder = "明日方舟 或 hwnd:0x...";
        targetInput.value = $("pc-window-target")?.value || "";
      } else {
        targetInput.placeholder = "127.0.0.1:16384";
        targetInput.value = $("serial")?.value || "";
      }
    }
    if (picker && legacyPicker && legacyPickerField) {
      const showPicker = isPc && !legacyPickerField.hidden && legacyPicker.options.length > 0;
      picker.hidden = !showPicker;
      if (showPicker && document.activeElement !== picker) {
        const sig = Array.from(legacyPicker.options).map((o) => `${o.value}|${o.textContent}`).join("\n");
        if (picker.dataset.sig !== sig) {
          picker.innerHTML = legacyPicker.innerHTML;
          picker.dataset.sig = sig;
        }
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
        lamp.className = "prts-lamp is-error";
        labelEl.textContent = "daemon 离线";
        metaEl.textContent = "等待 maad…";
        rawTitle = metaEl.textContent;
      } else if (st === "error" || conn?.state === "error") {
        lamp.className = "prts-lamp is-error";
        labelEl.textContent = "连接异常";
        metaEl.textContent = dispAddr || "请重新连接";
        rawTitle = rawAddr || metaEl.textContent;
      } else if (st === "running" || st === "paused") {
        lamp.className = "prts-lamp is-running";
        labelEl.textContent = st === "paused" ? "已暂停" : "运行中";
        const dev = conn?.device ? `${conn.device.width}×${conn.device.height}` : "";
        metaEl.textContent = [dispAddr, dev].filter(Boolean).join(" · ") || "—";
        rawTitle = [rawAddr, dev].filter(Boolean).join(" · ") || "—";
      } else if (st === "connected") {
        lamp.className = "prts-lamp is-idle";
        labelEl.textContent = "已连接";
        const dev = conn?.device ? `${conn.device.width}×${conn.device.height}` : "";
        metaEl.textContent = [dispAddr, dev].filter(Boolean).join(" · ") || "—";
        rawTitle = [rawAddr, dev].filter(Boolean).join(" · ") || "—";
      } else {
        lamp.className = "prts-lamp is-idle";
        labelEl.textContent = st === "connecting" ? "连接中" : "未连接";
        metaEl.textContent = "请刷新窗口或连接设备";
        rawTitle = metaEl.textContent;
      }
      metaEl.title = rawTitle;
    }

    const focusNotice = $("daily-focus-notice");
    if (focusNotice) {
      const connProvider = conn?.provider || (isPc ? "pc_window" : "adb");
      const inputMode = String(conn?.input_mode || $("pc-input-mode")?.value || "");
      const showFocus =
        connProvider === "pc_window" &&
        (inputMode.includes("foreground") || inputMode === "auto" || !conn);
      focusNotice.hidden = !showFocus;
    }

    const copyDisabled = (dstId, srcId) => {
      const dst = $(dstId);
      const src = $(srcId);
      if (dst && src) dst.disabled = src.disabled;
    };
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
      if (!daemonOk) {
        connBtn.title = "等待 maad 守护进程上线";
      } else if (otherOwner) {
        connBtn.title = `控制权由 ${ownerLabel} 持有，请先在右下角「战况与授权」手动接管`;
      } else if (a?.closed) {
        connBtn.title = "daemon 正在关闭，无法连接";
      } else if (busyConn) {
        connBtn.title = st === "connected" ? "当前设备已连接" : "设备连接或任务运行中";
      } else if (canAutoClaimGui) {
        connBtn.title = "点击将先获取/接回 GUI 控制权并连接设备";
      } else {
        connBtn.title = "连接目标设备或 PC 窗口";
      }
    }
    const discBtn = $("daily-btn-disconnect");
    if (discBtn) {
      discBtn.disabled = !daemonOk || bridge.state.busy || otherOwner || !!a?.closed || st === "idle" || st === "unknown";
      if (otherOwner) {
        discBtn.title = `控制权由 ${ownerLabel} 持有，请先在右下角「战况与授权」手动接管`;
      } else if (canAutoClaimGui && st !== "idle" && st !== "unknown") {
        discBtn.title = "点击将先获取/接回 GUI 控制权并断开设备";
      } else {
        discBtn.title = "断开当前设备连接";
      }
    }
    copyDisabled("daily-btn-probe", "btn-probe");
  }

  function extractLatestSanity() {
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

  function formatElapsed(ms) {
    const total = Math.max(0, Math.floor(ms / 1000));
    const m = String(Math.floor(total / 60)).padStart(2, "0");
    const s = String(total % 60).padStart(2, "0");
    return `${m}:${s}`;
  }

  function syncRunBannerAndActions() {
    if (!bridge) return;
    const st = bridge.state.status?.state || "unknown";
    const run = bridge.state.status?.current_run;
    const running = st === "running" || st === "paused";
    const opsBadge = $("daily-ops-badge");
    const banner = $("daily-run-banner");
    const preflightBtn = $("daily-btn-preflight");
    const enqueueBtn = $("daily-btn-enqueue-only");
    const selectedCount = DAILY_TASKS.filter((d) => selected.has(d.type) && isImplemented(d.type)).length;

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
            syncTaskCardTelemetry();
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
    const prevRun = state3d.running;
    state3d.running = running;
    if (prevRun !== running) {
      applyPerspectiveTransforms(true);
    }
  }

  function syncStatusAndGrants() {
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
            const isJumpable = ev.kind !== "connection.changed";
            if (isJumpable) {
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
    if (modeBadge && !previewData) {
      modeBadge.textContent = bridge.canWrite() ? "控制权抓帧" : "只读待机";
    }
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
      const info = await bridge.rpc("frame.get", {
        frame_id: frame.frame_id,
        delivery: "base64",
      });
      if (!info?.bytes_base64) {
        setPreviewStatus("帧已保存，但 daemon 未返回 base64 图像数据。", true);
        return;
      }
      const fw = info.width || frame.width || 1280;
      const fh = info.height || frame.height || 720;
      const dets = window.MaaVisionHud.extractVisionDetectionsForFrame(info.frame_id || frame.frame_id, explicitTrace, fw, fh);
      applyPreviewFrame(
        { frame_id: info.frame_id || frame.frame_id, width: fw, height: fh },
        modeLabel,
        info.bytes_base64,
        dets,
        monitorTag,
      );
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
    if (!frameId) return;
    if (previewPending || autoFollowInFlight) return;
    const now = Date.now();
    if (now - lastAutoFollowAt < 900) return;
    lastAutoFollowAt = now;
    autoFollowInFlight = true;
    Promise.resolve(onFrameCaptured({ frame_id: frameId }, "trace.autofollow", trace))
      .catch(() => {})
      .finally(() => {
        autoFollowInFlight = false;
      });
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
      if (frame?.frame_id) {
        await onFrameCaptured(frame, method);
      }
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
    lightboxData = {
      width: dims?.width || previewData?.width || 1280,
      height: dims?.height || previewData?.height || 720,
      detections: dets,
    };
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
      const info = await bridge.rpc("frame.get", {
        frame_id: frameId,
        delivery: "base64",
      });
      if (!info?.bytes_base64) {
        bridge.toast("daemon 未返回该帧的图像数据", "warn");
        return;
      }
      const fw = info.width || 1280;
      const fh = info.height || 720;
      const dets = window.MaaVisionHud.extractVisionDetectionsForFrame(frameId, explicitTrace || null, fw, fh);
      openLightbox(
        `data:image/png;base64,${info.bytes_base64}`,
        `${metaLabel || frameId} · ${fw}×${fh}`,
        dets,
        { width: fw, height: fh },
      );
    } catch (e) {
      bridge.toast(`读取帧预览失败：${bridge.errText(e)}`, "err");
    }
  }

  // ---------------------------------------------------------------- preflight & session lifecycle
  function computePreflightPlan() {
    const rawDefs = DAILY_TASKS.filter((d) => selected.has(d.type) && isImplemented(d.type));
    const startupDef = DAILY_TASKS.find((d) => d.type === "StartUp");
    const sanityDef = DAILY_TASKS.find((d) => d.type === "SanityInspect");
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
      const params = readTaskParams(def);
      items.push({ def, params });
      if (!def.capability) {
        addSafe(def.name);
      } else {
        const defaultCount =
          typeof def.defaultBudget === "function"
            ? def.defaultBudget(readFightRuns())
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
          infrastBody.innerHTML = renderInfrastPreviewSummaryHtml(res, false);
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
    dlg.classList.toggle("prts-pointer-open", !lastInputWasKeyboard);
    if (!dlg.open) dlg.showModal();
    $("pf-btn-cancel")?.focus({ preventScroll: true });
  }

  async function revokeGrantIds(grantIds) {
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
    const preSanity = extractLatestSanity()?.current ?? null;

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
      sync();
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
    if (!runId) return null;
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
    const toRevoke = session.autoRevoke ? [...session.issuedGrantIds] : [];
    const revokedCount = toRevoke.length && bridge.canWrite() ? await revokeGrantIds(toRevoke) : 0;
    const postSanity = extractLatestSanity()?.current ?? null;
    showDebrief({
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
    if (!bridge) return;
    const defs = DAILY_TASKS.filter((d) => selected.has(d.type) && isImplemented(d.type));
    if (!defs.length) {
      bridge.toast("请先勾选至少一项行动", "warn");
      return;
    }
    await bridge.runExclusiveOp("daily-enqueue-only", async () => {
      let added = 0;
      for (const def of defs) {
        let params;
        try {
          params = readTaskParams(def);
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
    $("daily-conn-provider")?.addEventListener("change", (e) => {
      const legacy = $("conn-provider");
      if (legacy) {
        legacy.value = e.target.value;
        legacy.dispatchEvent(new Event("change", { bubbles: true }));
      }
      syncConnBar();
    });
    $("daily-conn-target")?.addEventListener("input", (e) => {
      const isPc = ($("conn-provider")?.value || "adb") === "pc_window";
      const dst = isPc ? $("pc-window-target") : $("serial");
      if (dst) dst.value = e.target.value;
      bridge.saveInputs();
    });
    $("daily-conn-picker")?.addEventListener("change", (e) => {
      const legacy = $("pc-window-picker");
      if (legacy) {
        legacy.value = e.target.value;
        legacy.dispatchEvent(new Event("change", { bubbles: true }));
      }
      if ($("daily-conn-target") && e.target.value) {
        $("daily-conn-target").value = e.target.value;
      }
    });
    async function ensureGuiLeaseThenClick(legacyBtnId) {
      if (!bridge) return;
      if (bridge.canWrite()) {
        $(legacyBtnId)?.click();
        return;
      }
      const a = bridge.state.authority;
      if (a?.owner && a.owner !== "gui") {
        const ownerLabel = bridge.OWNER_LABELS?.[a.owner] || a.owner;
        bridge.toast?.(`控制权由 ${ownerLabel} 持有，请先在右下角「战况与授权」手动接管`, "warn");
        return;
      }
      if (a?.closed) {
        bridge.toast?.("daemon 正在关闭，无法执行操作", "warn");
        return;
      }
      await bridge.takeControl?.();
      const targetBtn = $(legacyBtnId);
      if (bridge.canWrite() && targetBtn && !targetBtn.disabled) {
        targetBtn.click();
      }
    }

    $("daily-btn-refresh-win")?.addEventListener("click", () => $("btn-refresh-windows")?.click());
    $("daily-btn-connect")?.addEventListener("click", () => void ensureGuiLeaseThenClick("btn-connect"));
    $("daily-btn-disconnect")?.addEventListener("click", () => void ensureGuiLeaseThenClick("btn-disconnect"));
    $("daily-btn-probe")?.addEventListener("click", () => $("btn-probe")?.click());
    $("daily-btn-pause")?.addEventListener("click", () => $("btn-pause")?.click());
    $("daily-btn-resume")?.addEventListener("click", () => $("btn-resume")?.click());
    $("daily-btn-stop")?.addEventListener("click", () => $("btn-stop")?.click());
    $("daily-btn-replay-splash")?.addEventListener("click", () => window.MaaSplash.playSplash(true));
    $("daily-btn-lease")?.addEventListener("click", (e) => {
      const mode = e.currentTarget.dataset.mode;
      if (mode === "release") $("release-control")?.click();
      else $("take-control")?.click();
    });

    document.querySelectorAll("button[data-daily-preset]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const key = btn.dataset.dailyPreset;
        const list = PRESETS[key];
        if (!list) return;
        selected.clear();
        for (const t of list) {
          if (isImplemented(t)) selected.add(t);
        }
        renderTaskList();
        syncRunBannerAndActions();
        bridge.toast(`已应用预设：${btn.textContent}`, "ok");
      });
    });

    $("daily-btn-save-preset")?.addEventListener("click", () => openPresetBar());
    $("daily-preset-confirm")?.addEventListener("click", () => confirmSaveCustomPreset());
    $("daily-preset-cancel")?.addEventListener("click", () => closePresetBar());
    $("daily-preset-name")?.addEventListener("keydown", (e) => {
      if (e.key === "Enter") {
        e.preventDefault();
        confirmSaveCustomPreset();
      } else if (e.key === "Escape") {
        e.preventDefault();
        closePresetBar();
      }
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
        if (stageInput) {
          stageInput.value = code;
          syncFightInputsToLegacy(stageInput);
        } else if ($("gf-stage-code")) {
          $("gf-stage-code").value = code;
        }
        syncStageChipActive(code);
        persistFightPrefs();
        return;
      }
      if (e.target.closest("#daily-infrast-import-btn")) {
        e.preventDefault();
        e.stopPropagation();
        $("daily-infrast-file")?.click();
        return;
      }
      if (e.target.closest("#daily-infrast-clear-btn")) {
        e.preventDefault();
        e.stopPropagation();
        infrastPrefs.schedule = null;
        infrastPrefs.scheduleFileName = "";
        infrastPrefs.shiftMode = "auto";
        infrastPreviewData = null;
        infrastPreviewError = "";
        saveInfrastPrefs();
        renderTaskList();
        return;
      }
      if (e.target.closest("#daily-infrast-preview-btn")) {
        e.preventDefault();
        e.stopPropagation();
        void runInlineInfrastPreview();
      }
    });

    $("daily-task-list")?.addEventListener("change", (e) => {
      const box = e.target.closest("input[data-daily-task]");
      if (box) {
        const t = box.dataset.dailyTask;
        if (box.checked) selected.add(t);
        else selected.delete(t);
        renderTaskList();
        syncRunBannerAndActions();
        return;
      }
      if (e.target.id === "daily-gf-auto") {
        syncFightInputsToLegacy(e.target);
        persistFightPrefs();
        return;
      }
      if (e.target.id === "daily-infrast-file") {
        const file = e.target.files?.[0];
        if (!file) return;
        const reader = new FileReader();
        reader.onload = () => {
          try {
            const parsed = JSON.parse(String(reader.result || ""));
            if (!parsed || !Array.isArray(parsed.plans) || !parsed.plans.length) {
              throw new Error("缺少有效的 plans 数组");
            }
            infrastPrefs.schedule = parsed;
            infrastPrefs.scheduleFileName = file.name || "";
            infrastPrefs.shiftMode = "auto";
            infrastPreviewData = null;
            infrastPreviewError = "";
            saveInfrastPrefs();
            bridge?.toast?.(`已导入排班：${parsed.title || file.name}（${parsed.plans.length} 班）`, "ok");
            renderTaskList();
          } catch (err) {
            bridge?.toast?.(`排班 JSON 解析失败：${err.message || err}`, "err");
          }
        };
        reader.readAsText(file, "utf-8");
        return;
      }
      if (e.target.id === "daily-infrast-layout") {
        infrastPrefs.layout = e.target.value;
        saveInfrastPrefs();
      } else if (e.target.id === "daily-infrast-shift") {
        infrastPrefs.shiftMode = e.target.value;
        saveInfrastPrefs();
      } else if (e.target.id === "daily-infrast-use-drones") {
        infrastPrefs.useDrones = !!e.target.checked;
        saveInfrastPrefs();
        renderTaskList();
      } else if (e.target.id === "daily-infrast-drone-kind") {
        infrastPrefs.droneKind = e.target.value;
        saveInfrastPrefs();
      } else if (e.target.id === "daily-infrast-drone-order") {
        infrastPrefs.droneOrder = e.target.value;
        saveInfrastPrefs();
      } else if (["daily-infrast-morale", "daily-infrast-dorm-full", "daily-infrast-drone-index", "daily-infrast-drone-max"].includes(e.target.id)) {
        if (e.target.id === "daily-infrast-morale") infrastPrefs.moraleThreshold = Number(e.target.value);
        if (e.target.id === "daily-infrast-dorm-full") infrastPrefs.dormFullMorale = Number(e.target.value);
        if (e.target.id === "daily-infrast-drone-index") infrastPrefs.droneIndex = Number(e.target.value);
        if (e.target.id === "daily-infrast-drone-max") infrastPrefs.droneMaxSpend = Number(e.target.value);
        saveInfrastPrefs();
      }
    });
    $("daily-task-list")?.addEventListener("input", (e) => {
      if (["daily-gf-stage", "daily-gf-runs", "daily-gf-min-sanity"].includes(e.target.id)) {
        syncFightInputsToLegacy(e.target);
        if (e.target.id === "daily-gf-stage") syncStageChipActive(e.target.value);
        persistFightPrefs();
      } else if (e.target.id === "daily-infrast-morale") {
        infrastPrefs.moraleThreshold = Number(e.target.value);
        saveInfrastPrefs();
      } else if (e.target.id === "daily-infrast-dorm-full") {
        infrastPrefs.dormFullMorale = Number(e.target.value);
        saveInfrastPrefs();
      } else if (e.target.id === "daily-infrast-drone-index") {
        infrastPrefs.droneIndex = Number(e.target.value);
        saveInfrastPrefs();
      } else if (e.target.id === "daily-infrast-drone-max") {
        infrastPrefs.droneMaxSpend = Number(e.target.value);
        saveInfrastPrefs();
      }
    });

    $("daily-activity-list")?.addEventListener("click", (e) => {
      const btn = e.target.closest("[data-activity-run]");
      if (!btn) return;
      const runId = btn.dataset.activityRun || "";
      if (!runId) {
        bridge?.toast?.("该记录暂无关联 run Trace", "warn");
        return;
      }
      bridge?.openTraceForRun?.(runId);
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
          behavior: state3d.reducedMotion ? "auto" : "smooth",
        });
      });
    });

    $("daily-tray-close-min")?.addEventListener("change", (e) => {
      const checked = !!e.target.checked;
      saveBoolPref("maa.closeToTray", checked);
      void bridge?.setCloseToTray?.(checked);
      syncAutoDrawer();
    });
    $("daily-auto-add-sched")?.addEventListener("click", () => {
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
        attach_params: !!infrastPrefs?.schedule,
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
      if (!bridge?.testWebhook) return;
      await bridge.testWebhook($("daily-auto-webhook")?.value);
      syncAutoDrawer();
    });
    $("daily-auto-save")?.addEventListener("click", () => void saveDailyAutomation());

    $("daily-btn-enqueue-only")?.addEventListener("click", () => void enqueueOnly());
    $("daily-btn-preflight")?.addEventListener("click", () => openPreflightDialog());
    $("daily-btn-capture")?.addEventListener("click", () => void capturePreview());
    $("daily-btn-load-trace-frame")?.addEventListener("click", () => void loadLatestTraceFrame());

    const dailyAutoFollowChk = $("daily-toggle-autofollow");
    if (dailyAutoFollowChk) {
      dailyAutoFollowChk.checked = autoFollowEnabled;
      dailyAutoFollowChk.addEventListener("change", () => setAutoFollowEnabled(dailyAutoFollowChk.checked));
    }
    const dailyHudChk = $("daily-toggle-vision-hud");
    const lbHudChk = $("lightbox-toggle-vision-hud");
    if (dailyHudChk) {
      dailyHudChk.checked = visionHudEnabled;
      dailyHudChk.addEventListener("change", () => window.MaaVisionHud.setVisionHudEnabled(dailyHudChk.checked));
    }
    if (lbHudChk) {
      lbHudChk.checked = visionHudEnabled;
      lbHudChk.addEventListener("change", () => window.MaaVisionHud.setVisionHudEnabled(lbHudChk.checked));
    }

    $("daily-preview-stage")?.addEventListener("click", () => {
      if (previewData?.dataUrl) {
        openLightbox(
          previewData.dataUrl,
          `${previewData.frameId} · ${previewData.width}×${previewData.height}`,
          previewData.detections,
          { width: previewData.width, height: previewData.height },
        );
      }
    });
    $("daily-preview-stage")?.addEventListener("keydown", (e) => {
      if ((e.key === "Enter" || e.key === " ") && previewData?.dataUrl) {
        e.preventDefault();
        openLightbox(
          previewData.dataUrl,
          `${previewData.frameId} · ${previewData.width}×${previewData.height}`,
          previewData.detections,
          { width: previewData.width, height: previewData.height },
        );
      }
    });

    $("daily-debrief-dismiss")?.addEventListener("click", () => dismissDebrief());
    $("daily-debrief-trace")?.addEventListener("click", () => {
      bridge?.openTraceForRun?.(currentDebrief?.lastRunId || null);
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
      if (!bridge.canWrite()) return;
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
      if (!bridge.canWrite()) return;
      const ids = (bridge.state.status?.policy?.grants || []).filter((g) => !g.revoked).map((g) => g.id);
      if (!ids.length) return;
      void bridge.runExclusiveOp("daily-revoke-all", async () => {
        const n = await revokeGrantIds(ids);
        bridge.toast(`已撤销 ${n} 项临时授权`, "ok");
        await bridge.pollCoreNow();
      });
    });

    // Splash controls
    $("prts-splash-skip")?.addEventListener("click", () => window.MaaSplash.skipSplash());
    window.addEventListener("keydown", (e) => {
      if (!window.MaaSplash?.isActive?.()) return;
      if (e.key === "Escape" || e.key === " " || e.key === "Enter") {
        e.preventDefault();
        window.MaaSplash.skipSplash();
      }
    });

    // Preflight dialog events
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

    // Monitor confidence strip hover cross-highlight
    const vstrip = $("daily-vision-strip");
    if (vstrip) {
      vstrip.addEventListener("mouseover", (e) => {
        const row = e.target.closest("[data-det-idx]");
        window.MaaVisionHud.setActiveMonitorDet(row ? row.dataset.detIdx : null);
      });
      vstrip.addEventListener("mouseleave", () => window.MaaVisionHud.setActiveMonitorDet(null));
    }

    // Lightbox events (focus trap + focus restore + hover/click dossier sync, zero RPC)
    const lbDlg = $("frame-lightbox");
    const lbDetList = $("lightbox-det-list");
    if (lbDetList) {
      lbDetList.addEventListener("mouseover", (e) => {
        const row = e.target.closest("[data-det-idx]");
        if (row) window.MaaVisionHud.setActiveLightboxDet(row.dataset.detIdx);
      });
      lbDetList.addEventListener("click", (e) => {
        const row = e.target.closest("[data-det-idx]");
        if (row) window.MaaVisionHud.setActiveLightboxDet(row.dataset.detIdx);
      });
      lbDetList.addEventListener("keydown", (e) => {
        if (e.key === "Enter" || e.key === " ") {
          const row = e.target.closest("[data-det-idx]");
          if (row) {
            e.preventDefault();
            window.MaaVisionHud.setActiveLightboxDet(row.dataset.detIdx);
          }
        }
      });
    }
    $("lightbox-close")?.addEventListener("click", () => lbDlg?.close());
    lbDlg?.addEventListener("click", (e) => {
      if (e.target === lbDlg) lbDlg.close();
    });
    lbDlg?.addEventListener("keydown", (e) => {
      if (e.key !== "Tab") return;
      const focusables = Array.from(lbDlg.querySelectorAll('button:not(:disabled), input:not(:disabled), [tabindex]:not([tabindex="-1"])'));
      if (!focusables.length) return;
      const first = focusables[0];
      const last = focusables[focusables.length - 1];
      if (e.shiftKey && document.activeElement === first) {
        e.preventDefault();
        last.focus();
      } else if (!e.shiftKey && document.activeElement === last) {
        e.preventDefault();
        first.focus();
      } else if (!lbDlg.contains(document.activeElement)) {
        e.preventDefault();
        first.focus();
      }
    });
    lbDlg?.addEventListener("close", () => {
      lightboxData = null;
      window.MaaVisionHud.refreshLightboxOverlay();
      const target = lightboxReturnFocus;
      lightboxReturnFocus = null;
      if (target && document.contains(target)) target.focus({ preventScroll: true });
    });

    // Focus/visibility silence, resize observers
    window.addEventListener("keydown", () => { lastInputWasKeyboard = true; }, true);
    window.addEventListener("pointerdown", () => {
      lastInputWasKeyboard = false;
      if (!state3d.focused) {
        state3d.focused = true;
        applyPerspectiveTransforms(false);
      }
    }, { capture: true, passive: true });
    document.addEventListener("mouseenter", () => {
      if (document.hasFocus() && !state3d.focused) {
        state3d.focused = true;
        applyPerspectiveTransforms(true);
      }
    });
    window.addEventListener("focus", () => {
      state3d.focused = true;
      applyPerspectiveTransforms(true);
    });
    window.addEventListener("blur", () => {
      state3d.focused = false;
      applyPerspectiveTransforms(true);
    });
    document.addEventListener("visibilitychange", () => {
      state3d.hidden = !!document.hidden;
      applyPerspectiveTransforms(true);
    });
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
    if (reducedMotionQuery.addEventListener) {
      reducedMotionQuery.addEventListener("change", (ev) => {
        state3d.reducedMotion = !!ev.matches;
        applyPerspectiveTransforms(false);
      });
    }
  }

  function sync() {
    if (!initialized || !bridge) return;
    hydrateSelectionFromCatalog();
    const daemonOk = !!bridge.state.daemon?.connected;
    const runActive = ["running", "paused", "connecting"].includes(bridge.state.status?.state || "");
    const sig = `${daemonOk}|${runActive}`;
    if (sig !== lastTaskListSig) {
      lastTaskListSig = sig;
      renderTaskList();
    } else {
      syncTaskCardTelemetry();
    }
    if (window.MaaSplash?.isActive?.()) window.MaaSplash.updateSplashTelemetry();
    syncConnBar();
    syncRunBannerAndActions();
    syncStatusAndGrants();
    syncPreviewControls();
    syncAutoDrawer();
    checkStandaloneDebrief();
    void tickSession();
  }

  function init(desktopBridge) {
    if (initialized) return;
    bridge = desktopBridge;
    initialized = true;
    const savedFight = window.MaaDailyPresets?.loadFightPrefs?.();
    if (savedFight) applyFightPrefsToLegacy(savedFight);
    bindEvents();
    renderCustomPresets();
    renderTaskList();
    const trayOn = loadBoolPref("maa.closeToTray", false);
    if ($("daily-tray-close-min")) $("daily-tray-close-min").checked = trayOn;
    void bridge?.setCloseToTray?.(trayOn);
    sync();
    if (!countdownTimer) {
      countdownTimer = setInterval(updateNextShiftBar, 1000);
    }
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
      previewData = {
        frameId: metaText || "fixture",
        width: fw,
        height: fh,
        ts: "--:--:--",
        mode: "识别帧",
        dataUrl,
        detections: Array.isArray(detections) ? detections : [],
      };
      if (img) {
        img.src = dataUrl;
        img.hidden = false;
      }
      if (ph) ph.hidden = true;
      if (stage) stage.classList.add("has-image");
      if (tag) tag.textContent = "PRTS // LIVE FEED";
      if ($("daily-preview-id")) $("daily-preview-id").textContent = `帧号：${previewData.frameId}`;
      if ($("daily-preview-dim")) $("daily-preview-dim").textContent = `${fw}×${fh}`;
      if ($("daily-preview-mode")) $("daily-preview-mode").textContent = "目标锁定测试";
      state3d.hasLiveImage = true;
    } else {
      previewData = null;
      if (img) {
        img.removeAttribute("src");
        img.hidden = true;
      }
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
    if (state3d.rafId) {
      cancelAnimationFrame(state3d.rafId);
      state3d.rafId = 0;
    }
    state3d.targetX = Number(snap.targetX) || 0;
    state3d.targetY = Number(snap.targetY) || 0;
    state3d.clientX = Number(snap.clientX) || 640;
    state3d.clientY = Number(snap.clientY) || 420;
    state3d.previewOverride = !!snap.previewOverride;
    if (snap.mass) {
      for (const k of ["far", "optics", "base", "sheen", "fore"]) {
        if (snap.mass[k]) {
          state3d.mass[k] = { x: Number(snap.mass[k].x) || 0, y: Number(snap.mass[k].y) || 0 };
        }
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
    setGrantsFixture,
    showDebriefFixture,
    setVisionHudEnabled: (on) => window.MaaVisionHud?.setVisionHudEnabled?.(on),
    applyPerspectiveTransforms,
    openLightbox,
    setActiveLightboxDet: (idx) => window.MaaVisionHud?.setActiveLightboxDet?.(idx),
    openPreflightDialog,
    playSplash: (force, seedOverride) => window.MaaSplash?.playSplash?.(force, seedOverride),
    previewSplashFixture: (seedStr, stepIdx) => window.MaaSplash?.previewSplashFixture?.(seedStr, stepIdx) ?? null,
    skipSplash: () => window.MaaSplash?.skipSplash?.(),
  };
})();
