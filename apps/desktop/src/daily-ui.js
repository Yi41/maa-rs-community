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
      type: "Award",
      name: "日常领奖",
      desc: "收取日常任务/邮件之外的可确认常规奖励",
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
      desc: "按既定规则执行基建排班（不消耗理智）",
      capability: "infrast:collect",
      riskTag: "写入基建",
      defaultBudget: 24,
      params: () => ({}),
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
      type: "MallBuyCredit",
      name: "信用商店购买",
      desc: "仅用免费信用点购买白名单普通材料（受每日上限与单价校验保护）",
      capability: "mall:buy_credit",
      riskTag: "消耗信用点",
      isHazard: true,
      defaultBudget: 1,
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

  // Vision HUD observer & active lightbox target
  let visionHudEnabled = loadBoolPref("maa.visionHud", true);
  let activeLightboxIdx = null;
  let previewResizeObserver = null;
  let lightboxResizeObserver = null;

  // Splash state
  const SPLASH_GLYPHS = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789#%&*+/<>=";
  const splashTimers = [];
  let splashActive = false;
  let splashClockTimer = null;
  let splashDecodeRaf = 0;
  let splashProgRaf = 0;
  let splashNonce = 0;
  let currentSplashOrbit = null;
  let bgOrbitEpochMs = performance.now();
  let orbitRefitRaf = 0;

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

  // ---------------------------------------------------------------- PRTS access handshake splash
  function buildSplashBarcodeSvg(seed, width = 148, height = 24) {
    let s = 2166136261;
    for (let i = 0; i < seed.length; i++) {
      s = Math.imul(s ^ seed.charCodeAt(i), 16777619) >>> 0;
    }
    const next = () => {
      s = (Math.imul(s, 1103515245) + 12345) >>> 0;
      return s;
    };
    let x = 0;
    let rects = "";
    while (x < width) {
      const r = next();
      const bar = 1 + ((r >>> 27) % 3);
      if (x + bar > width) break;
      rects += `<rect x="${x}" width="${bar}" height="${height}" fill="currentColor" fill-opacity="0.78"/>`;
      x += bar + 1 + ((r >>> 23) % 3);
    }
    return `<svg viewBox="0 0 ${width} ${height}" preserveAspectRatio="none" aria-hidden="true">${rects}</svg>`;
  }

  function makeSeededRng(seedStr) {
    let s = 2166136261;
    const str = String(seedStr || "PRTS");
    for (let i = 0; i < str.length; i++) {
      s = Math.imul(s ^ str.charCodeAt(i), 16777619) >>> 0;
    }
    return () => {
      s = (s + 0x6d2b79f5) >>> 0;
      let t = Math.imul(s ^ (s >>> 15), 1 | s);
      t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
      return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    };
  }

  function formatTimeSeed(date, nonce) {
    const pad2 = (n) => String(n).padStart(2, "0");
    const y = date.getFullYear();
    const m = pad2(date.getMonth() + 1);
    const d = pad2(date.getDate());
    const hh = pad2(date.getHours());
    const mm = pad2(date.getMinutes());
    const ss = pad2(date.getSeconds());
    const stamp = `${hh}${mm}${ss}`;
    const suffix = nonce > 0 ? `-${nonce}` : "";
    return {
      stamp,
      fullSeed: `${y}${m}${d}-${stamp}${suffix}`,
      label: nonce > 0 ? `${stamp}.${nonce}` : stamp,
    };
  }

  function getStageAspect() {
    const stage = $("prts-stage");
    const w = stage?.clientWidth || window.innerWidth || 1280;
    const h = stage?.clientHeight || window.innerHeight || 840;
    return Math.max(0.5, w / Math.max(1, h));
  }

  // Upgraded procedural Rhine orbit engine (ported from target/prts-rhine-orbit-lab.html):
  // - 6 weighted STYLES × 6 camera FRAMES × 4-candidate layoutPenalty selector
  // - AUTO extended curve materials (CASSINI / HYPOCYCLOID / INVOLUTE) + tangent CHORD envelope
  // - Top-level <defs> with unique radialGradient ID per SVG container (no hidden-node collisions)
  // - 3-tier strokeBoost calibration: splash 1.0 / daily 0.65 / debug 0.54
  const buildSplashOrbitSvg = (() => {
    const { sin, cos, PI, hypot } = Math;
    const tau = 2 * PI;
    const fx = (n) => n.toFixed(1);
    const xy = ([x, y]) => `${fx(x)} ${fx(y)}`;
    const inSafeZone = (x, y) => x >= 56 && x <= 1224 && y >= 96 && y <= 724;
    const LEVELS = {
      L0: [0.65, 0.055],
      L1: [0.78, 0.092],
      L2: [0.88, 0.135],
      L3: [1, 0.205],
      L4: [1.2, 0.34],
      L5: [1.4, 0.46],
      L6: [2, 1],
      MAIN: [1.5, 0.46],
    };
    const MAX_L5 = 2;
    const MAX_STRANDS = 8;
    const MAX_POINTS = 40;
    const STYLES = [
      ["ORBITAL", 25, 4, 3, 2, [5, 3], 1.32, 1],
      ["FIELD", 20, 3, 5, 1, [8, 6], 1.68, 0.87],
      ["MECHANICAL", 20, 4, 1.5, 1, [4, 3], 1.15, 0.96],
      ["HARMONIC", 15, 3, 3, 1, [6, 6], 1.45, 1.08],
      ["TRANSIT", 12, 2, 5, 2, [4, 2], 1.62, 0.81],
      ["MINIMAL", 8, 2, 15, 0, [2, 0], 1.22, 0.88],
    ].map(([name, weight, rings, step, rails, counts, power, gain]) => ({
      name, weight, rings, step, rails, counts, power, gain,
    }));
    const VARIANT_CFG = {
      splash: { strokeBoost: 1.0, widthScale: 1.0, gradId: "prts-splash-ink", accentPfx: "prts" },
      prts: { strokeBoost: 1.18, widthScale: 1.0, gradId: "prts-bg-ink", accentPfx: "prts" },
      dbg: { strokeBoost: 1.0, widthScale: 1.0, gradId: "dbg-bg-ink", accentPfx: "dbg" },
    };

    function pickStyle(u) {
      let ticket = u * STYLES.reduce((sum, s) => sum + s.weight, 0);
      return STYLES.find((s) => (ticket -= s.weight) < 0) || STYLES[STYLES.length - 1];
    }

    const FRAMES = [
      { name: "偏心", dx: [100, 148], dy: [8, 36], angle: [7, 16], zoom: [0.84, 0.96], quiet: 174 },
      { name: "对角", dx: [28, 54], dy: [30, 57], angle: [29, 41], zoom: [0.92, 1.04], quiet: 186 },
      { name: "双焦点", dx: [135, 166], dy: [0, 20], angle: [4, 12], zoom: [0.72, 0.83], quiet: 152 },
      { name: "局部放大", dx: [128, 175], dy: [42, 72], angle: [10, 25], zoom: [1.26, 1.42], quiet: 210 },
      { name: "环抱", dx: [0, 24], dy: [0, 14], angle: [5, 15], zoom: [1.02, 1.12], quiet: 226 },
      { name: "潮汐", dx: [54, 96], dy: [18, 44], angle: [14, 26], zoom: [0.9, 1.02], quiet: 192 },
    ];

    function design(art, style) {
      const f = FRAMES[Math.floor(art() * FRAMES.length)];
      const range = ([a, b]) => a + (b - a) * art();
      const side = art() < 0.5 ? -1 : 1;
      const tilt = range(f.angle) * (art() < 0.5 ? -1 : 1);
      return {
        style,
        name: f.name,
        side,
        tilt,
        dx: side * range(f.dx),
        dy: Math.sign(tilt) * side * range(f.dy),
        zoom: range(f.zoom),
        quiet: f.quiet,
        a: range([750, 846]),
        b: range([f.quiet + 24, f.quiet + 74]),
      };
    }

    function pens(strokeBoost, widthScale) {
      const op = (base) => Math.min(1, base * strokeBoost).toFixed(3);
      const sw = (base) => (base * widthScale).toFixed(2);
      function pen(level, dash = "", color = "currentColor", gain = 1) {
        const [width, alpha] = LEVELS[level];
        const opacity = level === "L6" ? alpha : op(alpha * gain);
        return `stroke="${color}" stroke-opacity="${opacity}" stroke-width="${sw(width)}"` +
          (dash ? ` stroke-dasharray="${dash}"` : "");
      }
      const path = (d, ...style) => `<path d="${d}" ${pen(...style)} stroke-linejoin="round"/>`;
      return { pen, path };
    }

    function motherCurve(cx, cy, polar, familyIdx, phi, u, v, w) {
      let family = "ROSETTE";
      let formula = "";
      let harmonicK = 3;
      let point;
      let ribbonSpan;
      const chords = [];
      if (familyIdx === 0) {
        family = "ROSETTE";
        const k = 3 + Math.floor(u * 5);
        harmonicK = Math.max(2, Math.min(6, k));
        const a = 0.1 + v * 0.11;
        const r0 = 310 + w * 58;
        ribbonSpan = (tau * 1.32) / k;
        point = (t, s = 0) => polar(r0 * (1 - 0.09 * s) * (1 + a * cos(k * t + phi + (s * PI) / k)), t);
        formula = `r(θ) = R(1 + ${a.toFixed(2)}·cos(${k}θ))`;
      } else if (familyIdx === 1) {
        family = "EPITROCHOID";
        const k = 3 + Math.floor(u * 4);
        harmonicK = Math.max(2, Math.min(6, k));
        const r = 52 + v * 18;
        const R = k * r;
        const d = r * (0.55 + w * 0.45);
        const norm = 365 / (R + r + d);
        ribbonSpan = (tau * 1.18) / k;
        point = (t, s = 0) => {
          const A = (R + r) * norm - 32 * s;
          const D = d * norm * (1 - 0.52 * s);
          const angU = t + phi;
          const angV = (k + 1) * t + phi + 0.32 * s;
          return [cx + A * cos(angU) - D * cos(angV), cy + A * sin(angU) - D * sin(angV)];
        };
        formula = `EPITROCHOID · R:r = ${k}:1`;
      } else if (familyIdx === 2) {
        family = "LISSAJOUS";
        const pairs = [[3, 2], [4, 3], [5, 4], [5, 3]];
        const [a, b] = pairs[Math.floor(u * pairs.length)];
        harmonicK = Math.max(2, Math.min(6, a));
        const delta = (0.2 + v * 0.35) * PI;
        ribbonSpan = (PI * 0.94) / a;
        point = (t, s = 0) => [
          cx + (430 - 32 * s) * sin(a * t + delta + 0.09 * s),
          cy + (295 - 18 * s) * sin(b * t - 0.07 * s),
        ];
        formula = `LISSAJOUS · ω=${a}:${b} · δ=${(delta / PI).toFixed(2)}π`;
      } else {
        family = "CHORD";
        const m = 2 + Math.floor(u * 3);
        harmonicK = Math.max(2, Math.min(6, m));
        const R = 350 + v * 44;
        const N = 52;
        ribbonSpan = (tau * 0.74) / (m - 1);
        point = (t, s = 0) => {
          const angU = t + phi;
          const angV = m * t + phi;
          const scale = (R - 34 * s) / (m + 1);
          return [cx + scale * (m * cos(angU) + cos(angV)), cy + scale * (m * sin(angU) + sin(angV))];
        };
        for (let i = 0; i < N; i++) {
          const t = (i * tau) / N;
          chords.push([polar(R, t + phi), polar(R, m * t + phi)]);
        }
        formula = `CHORD ENVELOPE · k=${m} · N=${N}`;
      }
      return { family, formula, harmonicK, point, ribbonSpan, chords };
    }

    function model(seedStr) {
      const rng = makeSeededRng(seedStr);
      const cx = Math.round(640 + (rng() * 160 - 40));
      const cy = Math.round(420 + (rng() * 60 - 30));
      const polar = (r, t) => [cx + r * cos(t), cy + r * sin(t)];
      const ringCount = 3 + (rng() > 0.45 ? 1 : 0);
      const dashSets = ["", "12 8", "28 10 4 10", "2 8"];
      const baseRadii = [232 + rng() * 28, 312 + rng() * 30, 392 + rng() * 30, 456 + rng() * 18];
      const rTick = baseRadii[1];
      const rOuter = baseRadii[2];
      const rings = Array.from({ length: ringCount }, (_, i) => {
        const dash = dashSets[(i + Math.floor(rng() * dashSets.length)) % dashSets.length];
        return { r: baseRadii[i], dash, gain: 0.84 + 0.28 * rng() };
      });
      const startDeg = Math.floor(rng() * 360);
      const sectors = [
        { from: startDeg, span: 66 + Math.floor(rng() * 14) },
        { from: startDeg + 175, span: 58 + Math.floor(rng() * 14) },
      ];
      const vernFrom = startDeg + 18 + Math.floor(rng() * 20);
      const vernSpan = 10 + Math.floor(rng() * 7);
      const satAng = ((startDeg + 112 + Math.floor(rng() * 34)) * PI) / 180;
      const satX = cx + cos(satAng) * rOuter;
      const satY = cy + sin(satAng) * rOuter;
      const satR = 96 + rng() * 48;
      const familyIdx = Math.floor(rng() * 4);
      const phi = rng() * tau;
      const curve = motherCurve(cx, cy, polar, familyIdx, phi, rng(), rng(), familyIdx < 2 ? rng() : 0);
      const dir = rng() > 0.5 ? 1 : -1;
      const sweepDeg = 20 + rng() * 16;
      const curveSweepDeg = 10 + rng() * 10;
      return {
        cx, cy, polar, rings, rTick, rOuter, sectors, vernFrom, vernSpan,
        satAng, satX, satY, satR, ...curve, dir, sweepDeg, curveSweepDeg,
      };
    }

    const MATERIALS = {
      ORBITAL: ["CASSINI", "INVOLUTE"],
      FIELD: ["CASSINI"],
      MECHANICAL: ["HYPOCYCLOID", "INVOLUTE"],
      HARMONIC: ["HYPOCYCLOID", "CASSINI"],
      TRANSIT: ["INVOLUTE"],
      MINIMAL: [],
    };

    function material(seed, m, f) {
      const pool = MATERIALS[f.style.name];
      const rand = makeSeededRng(`MATERIAL/${seed}`);
      if (!pool.length || rand() >= 0.36) return m;
      const family = pool[Math.floor(rand() * pool.length)];
      const phase = tau * rand();
      const u = rand();
      let formula;
      let harmonicK;
      let ribbonSpan;
      let branches;
      let open = false;
      if (family === "CASSINI") {
        const b = u < 0.5 ? 0.9 + 0.16 * u : 1.06 + 0.54 * (u - 0.5);
        const q = b * b;
        const split = b < 1;
        branches = (split ? [1, -1] : [1]).map((sign) => (t) => {
          const a = split ? t : 2 * t;
          const x = 1 + q * cos(a);
          const y = q * sin(a);
          const angle = split ? Math.atan2(y, x) / 2 : t + Math.atan2(-sin(a), q + cos(a)) / 2;
          const r = sign * Math.sqrt(hypot(x, y));
          return [r * cos(angle), r * sin(angle)];
        });
        harmonicK = split ? 3 : 5;
        ribbonSpan = split ? 2.7 : 1.65;
        formula = `CASSINI · b/a=${b.toFixed(2)} · ${split ? "双叶" : "单环"}`;
      } else if (family === "HYPOCYCLOID") {
        const k = 4 + Math.floor(4 * u);
        const h = k - 1;
        branches = [(t) => [h * cos(t) + cos(h * t), h * sin(t) - sin(h * t)]];
        harmonicK = h;
        ribbonSpan = (1.25 * tau) / k;
        formula = `HYPOCYCLOID · R:r=${k}:1`;
      } else {
        const turns = 1.18 + 0.42 * u;
        open = true;
        branches = [(t) => {
          const a = turns * t;
          return [cos(a) + a * sin(a), sin(a) - a * cos(a)];
        }];
        harmonicK = 3;
        ribbonSpan = 1.35;
        formula = `INVOLUTE · θ≤${(2 * turns).toFixed(2)}π`;
      }
      return { ...m, family, formula, harmonicK, ribbonSpan, branches, phase, open, chords: [] };
    }

    function fitBranches(m, f, place, steps = 360, ratio = 1280 / 840) {
      const { cx, cy, phase, branches } = m;
      const [px, py] = place([cx, cy]);
      const safeRatio = Math.max(0.5, Number(ratio) || 1280 / 840);
      const halfW = Math.min(640, 420 * safeRatio);
      const halfH = Math.min(420, 640 / safeRatio);
      const limit = Math.max(1, Math.min(halfW - Math.abs(cx - 640), halfH - Math.abs(cy - 420)) - 12);
      const k = Math.min(1, (0.52 * limit) / (hypot(px - cx, py - cy) || 1));
      const dx = (px - cx) * k;
      const dy = (py - cy) * k;
      const ox = cx + dx;
      const oy = cy + dy;
      const room = limit * limit - dx * dx - dy * dy;
      const a = cos(phase);
      const b = sin(phase);
      const curves = branches.map((fn) => (t) => {
        const [x, y] = fn(t);
        const [X, Y] = place([cx + a * x - b * y, cy + b * x + a * y]);
        return [X - px, Y - py];
      });
      let radius = 0;
      let cap = Infinity;
      const centers = curves.map((fn) => {
        let sx = 0;
        let sy = 0;
        for (let i = 0; i <= steps; i++) {
          const [x, y] = fn((tau * i) / steps);
          const r = hypot(x, y);
          if (i < steps) {
            sx += x;
            sy += y;
          }
          radius = Math.max(radius, r);
          const dot = dx * x + dy * y;
          if (r > 0) cap = Math.min(cap, (Math.sqrt(dot * dot + room * r * r) - dot) / (r * r));
        }
        return [sx / steps, sy / steps];
      });
      const scale = Math.min((368 * f.zoom) / radius, cap);
      return curves.map((fn, i) => (t, s = 0) => {
        const [x, y] = fn(t);
        const [mx, my] = centers[i];
        const w = s * (curves.length > 1 ? 0.25 : 0.12);
        return [ox + scale * (x + w * (mx - x)), oy + scale * (y + w * (my - y))];
      });
    }

    function axes({ cx, cy }, { path }, quiet) {
      return [
        path(`M0 ${cy}H${cx - quiet}M${cx + quiet} ${cy}H1280M${cx} 0V${cy - quiet}M${cx} ${cy + quiet}V840`, "L0", "8 10 1 10"),
        path(`M${cx - 26} ${cy}h17m18 0h17M${cx} ${cy - 26}v17m0 18v17`, "L2"),
      ];
    }

    function dial(m, frame, { pen, path }, accentPfx) {
      const { cx, cy, polar, rTick, rOuter, sectors, vernFrom, vernSpan } = m;
      const { style, a, b, tilt, dx } = frame;
      const ringParts = m.rings.slice(0, style.rings).map(({ r, dash, gain }, i) =>
        `<circle cx="${cx}" cy="${cy}" r="${fx(r)}" ${pen(["L1", "L2", "L3", "L1"][i], dash, "currentColor", 0.85 * gain)}/>`,
      );
      const pivot = `rotate(${fx(tilt)} ${cx} ${cy})`;
      for (const offset of [0, 18].slice(0, style.rails)) {
        const railPen = offset ? pen("L1", "18 7 2 7") : pen(style.name === "TRANSIT" ? "L3" : "L2");
        ringParts.push(`<ellipse transform="${pivot}" cx="${cx - dx}" cy="${cy + offset}" rx="${fx(a)}" ry="${fx(b + offset)}" ${railPen}/>`);
      }
      for (const [i, sec] of sectors.entries()) {
        const at = (r, deg) => xy(polar(r, ((sec.from + deg) * PI) / 180));
        const arc = (r, start, end) => `M${at(r, start)}A${fx(r)} ${fx(r)} 0 0 1 ${at(r, end)}`;
        ringParts.push(
          path(arc(rTick, 0, sec.span), "L3"),
          path(arc(rTick - 5, 0, sec.span * 0.34), i < MAX_L5 && style.name !== "MINIMAL" ? "L5" : "L3"),
          path(arc(rOuter + 9, 8, sec.span + 16), "L2", "1 5"),
        );
        const ticks = ["", "", ""];
        for (let d = 0; d <= sec.span; d += style.step) {
          const tier = d % 15 === 0 ? 2 : d % 3 === 0 ? 1 : 0;
          ticks[tier] += `M${at(rTick + 2, d)}L${at(rTick + [5, 8, 17][tier], d)}`;
        }
        ringParts.push(path(ticks[0], "L2"), path(ticks[1], "L3"), path(ticks[2], "L4"));
      }
      const va1 = (vernFrom * PI) / 180;
      const va2 = ((vernFrom + vernSpan) * PI) / 180;
      ringParts.push(
        `<path d="M ${fx(cx + cos(va1) * (rTick + 6))} ${fx(cy + sin(va1) * (rTick + 6))} A ${fx(rTick + 6)} ${fx(rTick + 6)} 0 0 1 ${fx(cx + cos(va2) * (rTick + 6))} ${fx(cy + sin(va2) * (rTick + 6))}" class="${accentPfx}-orbit-accent-stroke" ${pen("L6")}/>`,
      );
      return ringParts;
    }

    function satellite(m, { pen, path }, accentPfx) {
      const { cx, cy, polar, rOuter, satAng, satX, satY, satR } = m;
      const ringParts = [
        `<circle cx="${fx(satX)}" cy="${fx(satY)}" r="${fx(satR)}" ${pen("L3")}/>`,
        `<line x1="${cx}" y1="${cy}" x2="${fx(satX)}" y2="${fx(satY)}" ${pen("L0", "4 6")}/>`,
      ];
      const satParts = [
        `<circle cx="${fx(satX)}" cy="${fx(satY)}" r="${fx(satR * 0.62)}" ${pen("L3", "6 6")}/>`,
        `<circle cx="${fx(satX)}" cy="${fx(satY)}" r="${fx(satR * 0.68)}" ${pen("L4", `32 ${fx(tau * satR * 0.68 - 32)}`)}/>`,
      ];
      const gap = 2 * Math.asin(satR / (2 * rOuter));
      for (const t of [satAng - gap, satAng + gap]) {
        ringParts.push(path(`M${xy(polar(rOuter - 7, t))}L${xy(polar(rOuter + 7, t))}`, "L4"));
      }
      if (inSafeZone(satX, satY)) {
        ringParts.push(`<rect x="${fx(satX - 2.5)}" y="${fx(satY - 2.5)}" width="5" height="5" class="${accentPfx}-orbit-accent"/>`);
      }
      return { ringParts, satParts };
    }

    function placement({ cx, cy, satAng }, f) {
      const dual = f.name === "双焦点";
      const angle = (f.tilt * PI) / 180;
      const dx = dual ? -Math.abs(f.dx) * cos(satAng) : f.dx;
      const dy = dual ? -Math.abs(f.dx) * sin(satAng) : f.dy;
      const a = cos(angle) * f.zoom;
      const b = sin(angle) * f.zoom;
      return ([x, y]) => [cx + dx + a * (x - cx) - b * (y - cy), cy + dy + b * (x - cx) + a * (y - cy)];
    }

    function wings(points, { cx, cy, satX, satY, satR }, { side, quiet }, steps = 360, visit) {
      const samples = [];
      for (const point of points) {
        for (let i = 0; i < steps; i++) {
          const t = (tau * i) / steps;
          const [x, y] = point(t);
          const r = hypot(x - cx, y - cy);
          if (visit) visit(x, y, r, i);
          if (r > quiet + 12 && inSafeZone(x, y)) samples.push({ point, t, x, y, r });
        }
      }
      const picks = [];
      for (const sign of [side, -side]) {
        let best;
        let high = -Infinity;
        for (const p of samples) {
          const gap = picks.length ? hypot(p.x - picks[0].x, p.y - picks[0].y) : 0;
          if (picks.length && gap < 180) continue;
          const clearance = Math.min(0, hypot(p.x - satX, p.y - satY) - satR - 12);
          const score = p.r + 0.48 * sign * (p.x - cx) + 0.25 * gap + clearance - 0.18 * Math.abs(p.y - cy);
          if (score > high) {
            best = p;
            high = score;
          }
        }
        if (best) picks.push(best);
      }
      return picks;
    }

    function trace(fn, harmonicK, start, span) {
      const n = Math.max(16, Math.ceil((span / tau) * (harmonicK + 1) * 14));
      const step = span / n;
      const eps = 0.0001;
      const scale = step / (6 * eps);
      let d = "";
      let outgoing;
      for (let i = 0; i <= n; i++) {
        const t = start + i * step;
        const [x, y] = fn(t);
        const p = fn(t - eps);
        const q = fn(t + eps);
        const dx = (q[0] - p[0]) * scale;
        const dy = (q[1] - p[1]) * scale;
        d += i ? `C${outgoing} ${xy([x - dx, y - dy])} ${xy([x, y])}` : `M${xy([x, y])}`;
        outgoing = xy([x + dx, y + dy]);
      }
      return d;
    }

    function brokenArc(point, m, rand) {
      const n = 256;
      const dist = [0];
      let prev = point(0);
      for (let i = 1; i <= n; i++) {
        const p = point((tau * i) / n);
        dist.push(dist[i - 1] + hypot(p[0] - prev[0], p[1] - prev[1]));
        prev = p;
      }
      const total = dist[n];
      function at(length) {
        let i = 1;
        while (i < n && dist[i] < length) i++;
        return (tau * (i - 1 + (length - dist[i - 1]) / (dist[i] - dist[i - 1] || 1))) / n;
      }
      const center = total * (0.22 + 0.56 * rand());
      const half = Math.min(total * 0.024, 8 + rand() * 9);
      const lo = at(center - half);
      const hi = at(center + half);
      const arc = (start, end) => trace(point, m.harmonicK, start, end - start);
      const d = m.open ? arc(0, lo) + arc(hi, tau) : arc(hi, tau + lo);
      return { d, marker: point(at(center)) };
    }

    function strand(point, from, length, weight, gap) {
      const n = Math.min(MAX_POINTS - 1, Math.max(18, Math.ceil(length * 21)));
      const pts = Array.from({ length: n + 1 }, (_, j) => point(from + (length * j) / n, weight * sin((PI * j) / n) ** 2));
      const control = (i, dir) => {
        const p = pts[Math.max(0, i - 1)];
        const q = pts[Math.min(n, i + 1)];
        return xy(pts[i].map((x, k) => x + (dir * (q[k] - p[k])) / 6));
      };
      const dist = [0];
      if (gap >= 0) {
        for (let j = 1; j <= n; j++) {
          dist.push(dist[j - 1] + hypot(pts[j][0] - pts[j - 1][0], pts[j][1] - pts[j - 1][1]));
        }
      }
      const cut = gap >= 0 ? dist[n] * gap : -1;
      let d = `M${xy(pts[0])}`;
      for (let j = 1; j <= n; j++) {
        const skip = cut >= 0 && ((dist[j - 1] <= cut && dist[j] >= cut) || Math.abs((dist[j - 1] + dist[j]) / 2 - cut) < Math.min(12, dist[n] * 0.04));
        if (skip) d += `M${xy(pts[j])}`;
        else d += `C${control(j - 1, 1)} ${control(j, -1)} ${xy(pts[j])}`;
      }
      return d;
    }

    function wingPlan(m, f, wing) {
      const dense = m.family === "LISSAJOUS";
      const tide = f.name === "潮汐";
      const amount = f.style.counts[wing] * (dense ? 0.62 : 1) * (tide && wing ? 0.35 : 1);
      const count = Math.min(MAX_STRANDS, Math.round(amount));
      const span = m.ribbonSpan * (tide && !wing ? 1.24 : 1 - 0.2 * wing);
      const spread = (wing ? 0.92 : 1.22) * (tide ? 1.2 : 1);
      return { count, span, spread };
    }

    function ribbons(seed, m, f, picks, path, inkUrl) {
      const art = makeSeededRng(`FIBER/${seed}`);
      const lines = [];
      for (const [wing, p] of picks.entries()) {
        const { count, span, spread } = wingPlan(m, f, wing);
        let firstGap;
        for (let i = 1; i <= count; i++) {
          const u = i / count;
          const w = spread * (0.18 * u + 0.82 * u ** (f.style.power + 0.18));
          const length = span * (1.13 - 0.34 * u + 0.08 * art());
          const start = p.t - length * ((wing ? 0.65 - 0.15 * u : 0.28 + 0.15 * u) + 0.06 * art());
          const from = m.open ? Math.max(0, Math.min(tau - length, start)) : start;
          let gap = i % 3 === 1 ? 0.22 + 0.56 * art() : -1;
          if (i === 1) firstGap = gap;
          if (i === 2) gap = firstGap + (firstGap < 0.5 ? 0.19 : -0.19);
          const dash = i === 3 ? "1.2 3.8 6 3.8" : "";
          lines.push(path(strand(p.point, from, length, w, gap), i === count ? "L3" : "L2", dash, inkUrl, 1.2));
        }
      }
      return lines;
    }

    function buildInkDefs({ cx, cy }, f, gradId) {
      return `<defs><radialGradient id="${gradId}" gradientUnits="userSpaceOnUse" cx="${cx}" cy="${cy}" r="${f.quiet + 250}">` +
        `<stop offset="0" stop-color="currentColor" stop-opacity="0.18"/>` +
        `<stop offset="${(f.quiet / (f.quiet + 250)).toFixed(4)}" stop-color="currentColor" stop-opacity="0.34"/>` +
        `<stop offset="0.78" stop-color="currentColor" stop-opacity="0.98"/>` +
        `<stop offset="1" stop-color="currentColor" stop-opacity="0.82"/>` +
        `</radialGradient></defs>`;
    }

    function trajectoryBody(seed, m, f, { pen, path }, gradId, accentPfx, aspect) {
      const { cx, cy, point: base, chords } = m;
      const place = placement(m, f);
      const points = m.branches ? fitBranches(m, f, place, 360, aspect) : [(t, s = 0) => place(base(t, s))];
      const picks = wings(points, m, f);
      const inkUrl = `url(#${gradId})`;
      const curveParts = [];
      if (chords.length) {
        const d = chords.map(([a, b]) => `M${xy(place(a))}L${xy(place(b))}`).join("");
        curveParts.push(path(d, "L1", "", inkUrl));
      }
      curveParts.push(...ribbons(seed, m, f, picks, path, inkUrl));
      const gain = f.style.gain * (m.family === "LISSAJOUS" ? 0.77 : 1);
      const rand = makeSeededRng(`CUT/${seed}`);
      for (const [i, point] of points.entries()) {
        const { d, marker: [x, y] } = brokenArc(point, m, rand);
        curveParts.push(path(d, "MAIN", "", inkUrl, gain));
        if (i === 0 && rand() < 0.14 && f.style.name !== "MINIMAL" && inSafeZone(x, y) && hypot(x - cx, y - cy) > f.quiet + 12) {
          curveParts.push(`<circle cx="${fx(x)}" cy="${fx(y)}" r="2.2" fill="none" ${pen("L3", "", inkUrl)}/>`);
        }
      }
      for (const { x, y } of picks) {
        curveParts.push(`<rect x="${fx(x - 2.5)}" y="${fx(y - 2.5)}" width="5" height="5" class="${accentPfx}-orbit-accent"/>`);
      }
      return curveParts.join("");
    }

    function layoutPenalty(m, f) {
      const cells = new Float32Array(48);
      let peak = 0;
      let total = 0;
      function hit(x, y, weight) {
        if (x < 0 || x >= 1280 || y < 0 || y >= 840) return;
        const cell = Math.floor(y / 140) * 8 + Math.floor(x / 160);
        cells[cell] += weight;
        peak = Math.max(peak, cells[cell]);
        total += weight;
      }
      const { cx, cy, satX, satY, satR, rings, chords } = m;
      const ringCount = Math.min(rings.length, f.style.rings);
      const angle = (f.tilt * PI) / 180;
      const a = cos(angle);
      const b = sin(angle);
      for (let i = 0; i < 24; i++) {
        const t = (tau * i) / 24;
        const u = cos(t);
        const v = sin(t);
        for (let j = 0; j < ringCount; j++) {
          const r = rings[j].r;
          hit(cx + r * u, cy + r * v, 0.44);
        }
        if (i % 2 === 0) hit(satX + satR * u, satY + satR * v, 0.45);
        for (let j = 0; j < f.style.rails; j++) {
          const x = f.a * u - f.dx;
          const y = (f.b + 18 * j) * v + 18 * j;
          hit(cx + a * x - b * y, cy + b * x + a * y, 0.4);
        }
      }
      const place = placement(m, f);
      const curves = m.branches ? fitBranches(m, f, place, 32, 16 / 9) : [(t) => place(m.point(t))];
      const steps = 64 / curves.length;
      let clipped = 0;
      let stuck = 0;
      let last = -1;
      let first = -1;
      let prevX;
      let prevY;
      const picks = wings(curves, m, f, steps, (x, y, r, i) => {
        const weight = i ? Math.min(1.35, hypot(x - prevX, y - prevY) / 34) : 1;
        hit(x, y, weight);
        prevX = x;
        prevY = y;
        let near = -1;
        if (x < 0 || x >= 1280 || y < 60 || y >= 780) clipped++;
        else {
          if (x < 24 || x > 1256 || y < 84 || y > 756) clipped += 0.35;
          for (let j = 0; j < ringCount; j++) {
            if (Math.abs(r - rings[j].r) < 12) {
              near = j;
              break;
            }
          }
        }
        if (!i) first = near;
        else if (near >= 0 && near === last) stuck++;
        if (!m.open && i === steps - 1 && near >= 0 && near === first) stuck++;
        last = near;
      });
      for (const [wing, p] of picks.entries()) {
        const { count, span, spread } = wingPlan(m, f, wing);
        if (!count) continue;
        const start = p.t - span * (wing ? 0.59 : 0.4);
        const from = m.open ? Math.max(0, Math.min(tau - span, start)) : start;
        for (let j = 0; j < 8; j++) {
          const u = (j + 0.5) / 8;
          const [x, y] = p.point(from + span * u, 0.55 * spread * sin(PI * u) ** 2);
          hit(x, y, 0.065 * count);
        }
      }
      for (let i = 1; i < chords.length; i += 4) {
        const [x, y] = place(chords[i][0]);
        const [ex, ey] = place(chords[i][1]);
        for (let j = 1; j <= 5; j++) hit(x + ((ex - x) * j) / 6, y + ((ey - y) * j) / 6, 0.22);
      }
      let empty = 0;
      for (const mass of cells) if (mass < 1) empty++;
      const blank = empty / 48;
      const density = peak / total;
      const violation = Math.max(0, 0.3 - blank, blank - 0.65) + Math.max(0, density - 0.1);
      const crop = clipped / 64;
      const trim = f.name === "局部放大" ? Math.max(0, crop - 0.16) : crop;
      const cost = Math.abs(blank - 0.45) + 1.6 * trim + (2 * stuck) / 64;
      return violation > 0 ? 10 + 8 * violation + cost : cost;
    }

    return function buildOrbit(seedStr, initialAspect) {
      const base = model(seedStr);
      const art = makeSeededRng(`INK/${seedStr}`);
      const style = pickStyle(art());
      let f = design(art, style);
      const m = material(seedStr, base, f);
      let best = layoutPenalty(m, f);
      for (let i = 1; i < 4; i++) {
        const candidate = design(art, style);
        const penalty = layoutPenalty(m, candidate);
        if (penalty < best) {
          f = candidate;
          best = penalty;
        }
      }
      const { cx, cy, satX, satY, family, formula, harmonicK, dir, sweepDeg, curveSweepDeg } = m;
      const aspect0 = Math.max(0.5, Number(initialAspect) || 1280 / 840);
      const isFittedMaterial = !!m.branches;

      const buildCurveLayerInner = (variant, aspect) => {
        const vc = VARIANT_CFG[variant] || VARIANT_CFG.prts;
        const draw = pens(vc.strokeBoost, vc.widthScale);
        return trajectoryBody(seedStr, m, f, draw, vc.gradId, vc.accentPfx, Math.max(0.5, Number(aspect) || aspect0));
      };

      const splashDraw = pens(VARIANT_CFG.splash.strokeBoost, VARIANT_CFG.splash.widthScale);
      const splashAxes = axes(m, splashDraw, f.quiet).join("");
      const splashRings = dial(m, f, splashDraw, "prts");
      const splashSat = satellite(m, splashDraw, "prts");
      const splashCurve = buildCurveLayerInner("splash", aspect0);
      const svgInner =
        buildInkDefs(m, f, VARIANT_CFG.splash.gradId) +
        splashAxes +
        `<g id="prts-orbit-ring-layer">${splashRings.join("")}${splashSat.ringParts.join("")}${splashSat.satParts.join("")}</g>` +
        `<g id="prts-orbit-curve-layer">${splashCurve}</g>`;

      const buildBgSvgInner = (prefix, aspect) => {
        const pfx = prefix === "dbg" ? "dbg" : "prts";
        const vc = VARIANT_CFG[pfx];
        const draw = pens(vc.strokeBoost, vc.widthScale);
        const bgAxes = axes(m, draw, f.quiet).join("");
        const bgRings = dial(m, f, draw, pfx);
        const bgSat = satellite(m, draw, pfx);
        const ringDirCls = dir > 0 ? `${pfx}-orbit-cw` : `${pfx}-orbit-ccw`;
        const curveDirCls = dir > 0 ? `${pfx}-orbit-ccw` : `${pfx}-orbit-cw`;
        const satGroup = `<g class="${pfx}-bg-orbit-sat ${curveDirCls}" style="transform-origin: ${fx(satX)}px ${fx(satY)}px;">${bgSat.satParts.join("")}</g>`;
        const curveBody = buildCurveLayerInner(pfx, aspect);
        return (
          buildInkDefs(m, f, vc.gradId) +
          bgAxes +
          `<g class="${pfx}-bg-orbit-ring ${ringDirCls}" style="transform-origin: ${cx}px ${cy}px;">${bgRings.join("")}${bgSat.ringParts.join("")}${satGroup}</g>` +
          `<g class="${pfx}-bg-orbit-curve ${curveDirCls}" style="transform-origin: ${cx}px ${cy}px;">${curveBody}</g>`
        );
      };

      return {
        seed: seedStr,
        svgInner,
        buildBgSvgInner,
        buildCurveLayerInner,
        isFittedMaterial,
        styleName: style.name,
        frameName: f.name,
        family,
        formula,
        cx,
        cy,
        satX,
        satY,
        harmonicK,
        dir,
        sweepDeg,
        curveSweepDeg,
      };
    };
  })();

  function syncBackgroundOrbits(orbit) {
    if (!orbit) return;
    const aspect = getStageAspect();
    const dailySvg = $("daily-hangar-orbit");
    const dbgSvg = $("dbg-hangar-orbit");
    if (dailySvg) dailySvg.innerHTML = orbit.buildBgSvgInner("prts", aspect);
    if (dbgSvg) dbgSvg.innerHTML = orbit.buildBgSvgInner("dbg", aspect);
    bgOrbitEpochMs = performance.now();
  }

  function refitOrbitCurvesOnResize() {
    if (!currentSplashOrbit?.isFittedMaterial) return;
    cancelAnimationFrame(orbitRefitRaf);
    orbitRefitRaf = requestAnimationFrame(() => {
      orbitRefitRaf = 0;
      const orb = currentSplashOrbit;
      if (!orb?.isFittedMaterial) return;
      const aspect = getStageAspect();
      const splashLayer = $("prts-orbit-curve-layer");
      const dailyLayer = $("daily-hangar-orbit")?.querySelector(".prts-bg-orbit-curve");
      const dbgLayer = $("dbg-hangar-orbit")?.querySelector(".dbg-bg-orbit-curve");
      if (splashLayer) splashLayer.innerHTML = orb.buildCurveLayerInner("splash", aspect);
      if (dailyLayer) dailyLayer.innerHTML = orb.buildCurveLayerInner("prts", aspect);
      if (dbgLayer) dbgLayer.innerHTML = orb.buildCurveLayerInner("dbg", aspect);
    });
  }

  function resetBgOrbitZero() {
    if (!currentSplashOrbit) return;
    syncBackgroundOrbits(currentSplashOrbit);
  }

  function syncBgOrbitPhase(targetMode) {
    const isDaily = targetMode === "daily";
    const srcPfx = isDaily ? "dbg" : "prts";
    const dstPfx = isDaily ? "prts" : "dbg";
    const srcRoot = $(isDaily ? "dbg-hangar-orbit" : "daily-hangar-orbit");
    const dstRoot = $(isDaily ? "daily-hangar-orbit" : "dbg-hangar-orbit");
    if (!dstRoot) return;
    const layers = [
      ["bg-orbit-ring", 140],
      ["bg-orbit-curve", 210],
      ["bg-orbit-sat", 48],
    ];
    for (const [cls, periodSec] of layers) {
      const srcEl = srcRoot?.querySelector(`.${srcPfx}-${cls}`);
      const dstEl = dstRoot.querySelector(`.${dstPfx}-${cls}`);
      if (!dstEl) continue;
      let tMs = Math.max(0, performance.now() - bgOrbitEpochMs);
      const anim = srcEl?.getAnimations?.()?.[0];
      if (anim && typeof anim.currentTime === "number" && Number.isFinite(anim.currentTime)) {
        const delayMs = anim.effect?.getComputedTiming?.().delay;
        tMs = anim.currentTime - (typeof delayMs === "number" && Number.isFinite(delayMs) ? delayMs : 0);
      }
      const delaySec = (((tMs / 1000) % periodSec) + periodSec) % periodSec;
      dstEl.style.animationDelay = `-${delaySec.toFixed(3)}s`;
    }
  }

  function getCurrentOrbitMeta() {
    if (!currentSplashOrbit) return null;
    return {
      seed: currentSplashOrbit.seed,
      family: currentSplashOrbit.family,
      formula: currentSplashOrbit.formula,
      style: currentSplashOrbit.styleName,
      frame: currentSplashOrbit.frameName,
      cx: currentSplashOrbit.cx,
      cy: currentSplashOrbit.cy,
      dir: currentSplashOrbit.dir,
      isFittedMaterial: currentSplashOrbit.isFittedMaterial,
    };
  }

  function buildSplashMotionProfile(seedStr, harmonicK) {
    const rng = makeSeededRng(`KIN-${seedStr}`);
    const modeIdx = Math.floor(rng() * 4);
    const k = Math.max(2, Math.min(6, Number(harmonicK) || 3));
    const hPhase = rng() * Math.PI * 2;
    const hAmp = 0.14 + rng() * 0.08;
    const exp = 1.2 + rng() * 0.65;
    let mode = "DECEL";
    let baseFn = null;
    if (modeIdx === 0) {
      mode = "DECEL";
      baseFn = (u) => 0.34 + 1.85 * Math.pow(1 - u, exp);
    } else if (modeIdx === 1) {
      mode = "ACCEL";
      baseFn = (u) => 0.34 + 1.85 * Math.pow(u, exp);
    } else if (modeIdx === 2) {
      mode = "SURGE";
      const sExp = 1.35 + rng() * 0.75;
      baseFn = (u) => 0.24 + 2.15 * Math.pow(Math.sin(Math.PI * u), sExp);
    } else {
      mode = "SLINGSHOT";
      baseFn = (u) => 0.34 + 1.55 * Math.pow(Math.cos(Math.PI * u), 2);
    }

    const N = 256;
    const lut = new Float64Array(N + 1);
    let prevV = baseFn(0) * (1 + hAmp * Math.sin(hPhase));
    for (let i = 1; i <= N; i++) {
      const u = i / N;
      const curV = baseFn(u) * (1 + hAmp * Math.sin(k * Math.PI * u + hPhase));
      lut[i] = lut[i - 1] + 0.5 * (prevV + curV);
      prevV = curV;
    }
    const total = lut[N] || 1;
    for (let i = 1; i <= N; i++) lut[i] /= total;
    lut[N] = 1;

    return {
      mode,
      durationMs: Math.round(2050 + rng() * 250),
      sample(u) {
        const clamped = clamp01(u);
        const pos = clamped * N;
        const i0 = Math.floor(pos);
        if (i0 >= N) return 1;
        const frac = pos - i0;
        return lut[i0] + (lut[i0 + 1] - lut[i0]) * frac;
      },
    };
  }

  function applySplashRhythm(prog) {
    const p = clamp01(prog);
    setSplashProgress(p);
    const orb = currentSplashOrbit;
    if (!orb) return;
    const ringEl = $("prts-orbit-ring-layer");
    const curveEl = $("prts-orbit-curve-layer");
    if (ringEl) {
      const ringDeg = orb.dir * (p - 1) * orb.sweepDeg;
      const ringScale = 0.965 + 0.035 * p;
      ringEl.setAttribute(
        "transform",
        `translate(${orb.cx} ${orb.cy}) rotate(${ringDeg.toFixed(2)}) scale(${ringScale.toFixed(4)}) translate(${-orb.cx} ${-orb.cy})`,
      );
    }
    if (curveEl) {
      const curveDeg = -orb.dir * (p - 1) * orb.curveSweepDeg;
      const curveScale = 0.945 + 0.055 * p;
      curveEl.setAttribute(
        "transform",
        `translate(${orb.cx} ${orb.cy}) rotate(${curveDeg.toFixed(2)}) scale(${curveScale.toFixed(4)}) translate(${-orb.cx} ${-orb.cy})`,
      );
      curveEl.style.opacity = (0.38 + 0.62 * p).toFixed(3);
    }
  }

  function setSplashProgress(prog) {
    const p = clamp01(prog);
    const fill = $("prts-splash-prog-fill");
    const rail = $("prts-splash-prog-head-rail");
    if (fill) fill.style.transform = `scaleX(${p.toFixed(4)})`;
    if (rail) rail.style.transform = `translateX(${((p - 1) * 100).toFixed(3)}%)`;
  }

  const SPLASH_BEATS = [
    { atProg: 0.00, step: 0, prog: 0.14, tile: -1, phase: "HANDSHAKE", decode: "ESTABLISHING LOCAL SESSION", log: "01 // SESSION HANDSHAKE" },
    { atProg: 0.22, step: 1, prog: 0.34, tile: 0, phase: "IPC ATTACH", decode: "BINDING DAEMON DISCOVERY", log: "02 // ATTACHING TO MAAD BUS…" },
    { atProg: 0.48, step: 2, prog: 0.58, tile: 1, phase: "GRAPH SYNC", decode: "LOADING PIPELINE MANIFEST", log: "03 // INDEXING NODES & TEMPLATES…" },
    { atProg: 0.74, step: 3, prog: 0.80, tile: 2, phase: "OPTICS INIT", decode: "CALIBRATING TARGET-LOCK HUD", log: "04 // PREPARING OCR & CAPTURE PLANE…" },
    { atProg: 0.985, step: 4, prog: 1.00, tile: 3, phase: "READY", decode: "READ-ONLY INTERLOCK ENGAGED", log: "05 // TERMINAL ARMED · SAFE MODE" },
  ];

  function applySplashStepVisuals(b, skipProg) {
    const root = $("prts-splash");
    if (!root) return;
    const railItems = Array.from(root.querySelectorAll(".prts-srail-item"));
    const tiles = Array.from(root.querySelectorAll(".prts-stile"));
    const phaseEl = $("prts-splash-phase");
    const logEl = $("prts-splash-log");
    const lampEl = $("prts-splash-lamp");
    const linkEl = $("prts-srail-link");

    for (let i = 0; i < railItems.length; i++) {
      railItems[i].classList.toggle("is-done", i < b.step);
      railItems[i].classList.toggle("is-active", i === b.step);
    }
    for (let i = 0; i < tiles.length; i++) {
      tiles[i].classList.toggle("is-lit", i <= b.tile);
      tiles[i].classList.toggle("is-current", b.step < 4 && i === b.tile);
    }
    if (linkEl) linkEl.textContent = b.step > 0 ? "OK" : "INIT";
    if (!skipProg) setSplashProgress(b.prog);
    if (phaseEl) phaseEl.textContent = b.phase;
    if (logEl) logEl.textContent = b.log;
    if (lampEl) lampEl.className = b.step >= 4 ? "prts-lamp is-idle" : "prts-lamp is-running";
  }

  function updateSplashTelemetry() {
    const d = bridge?.state?.daemon;
    const r = d?.resource || {};
    const ocr = r.ocr || {};
    const conn = bridge?.state?.status?.connection;
    const activeGrants = (bridge?.state?.status?.policy?.grants || []).filter((g) => !g.revoked).length;
    const ocrMeta = ocr.rec_version ? String(ocr.rec_version).replace("_small_rec_infer", "") : "PP-OCRV6";
    const daemonMeta = d?.connected ? `PID ${d.pid ?? "?"}` : "WAIT";
    const resMeta = r.node_count ? `${r.node_count} NODES` : "SYNC";
    const gateMeta = bridge?.canWrite?.() ? "LEASE" : "SAFE";
    if ($("prts-srail-daemon")) $("prts-srail-daemon").textContent = daemonMeta;
    if ($("prts-srail-res")) $("prts-srail-res").textContent = resMeta;
    if ($("prts-srail-ocr")) $("prts-srail-ocr").textContent = ocrMeta.slice(0, 12);
    if ($("prts-srail-gate")) $("prts-srail-gate").textContent = gateMeta;

    if ($("prts-stile-maad")) $("prts-stile-maad").textContent = d?.connected ? `v${d.daemon_version || "0.1"} · IPC v1` : "IPC STANDBY";
    if ($("prts-stile-res")) {
      const variant = r.client_variant || "CN";
      $("prts-stile-res").textContent = r.template_count ? `${r.template_count} IMGS · ${variant}` : `${variant} IMGS`;
    }
    if ($("prts-stile-ocr")) {
      const dev = conn?.device;
      $("prts-stile-ocr").textContent = dev?.width && dev?.height
        ? `${dev.width}×${dev.height} · ${conn.provider === "pc_window" ? "WIN32" : "ADB"}`
        : "16:9 · IDLE";
    }
    if ($("prts-stile-gate")) {
      $("prts-stile-gate").textContent = activeGrants > 0 ? `${activeGrants} ACTIVE` : "0 ACTIVE · SAFE";
    }
  }

  function setSplashClock() {
    const el = $("prts-splash-clock");
    if (!el) return;
    el.textContent = new Date().toLocaleTimeString("zh-CN", { hour12: false });
  }

  function decodeSplashText(targetText, durationMs) {
    const el = $("prts-splash-decode");
    if (!el) return;
    if (splashDecodeRaf) {
      cancelAnimationFrame(splashDecodeRaf);
      splashDecodeRaf = 0;
    }
    if (splashProgRaf) {
      cancelAnimationFrame(splashProgRaf);
      splashProgRaf = 0;
    }
    if (state3d.reducedMotion) {
      el.textContent = targetText;
      return;
    }
    const start = performance.now();
    const tick = (now) => {
      if (!splashActive) return;
      const p = Math.min(1, (now - start) / Math.max(1, durationMs));
      const fixed = Math.floor(p * targetText.length);
      let out = "";
      for (let i = 0; i < targetText.length; i++) {
        const ch = targetText[i];
        if (i < fixed || ch === " " || ch === "·" || ch === "/") out += ch;
        else out += SPLASH_GLYPHS[(i * 7 + Math.floor(now / 36)) % SPLASH_GLYPHS.length];
      }
      el.textContent = out;
      if (p < 1) {
        splashDecodeRaf = requestAnimationFrame(tick);
      } else {
        splashDecodeRaf = 0;
      }
    };
    splashDecodeRaf = requestAnimationFrame(tick);
  }

  function clearSplashTimers() {
    while (splashTimers.length) clearTimeout(splashTimers.pop());
    if (splashClockTimer) {
      clearInterval(splashClockTimer);
      splashClockTimer = null;
    }
    if (splashDecodeRaf) {
      cancelAnimationFrame(splashDecodeRaf);
      splashDecodeRaf = 0;
    }
    if (splashProgRaf) {
      cancelAnimationFrame(splashProgRaf);
      splashProgRaf = 0;
    }
  }

  function finishSplash(instant) {
    const root = $("prts-splash");
    if (!root) return;
    clearSplashTimers();
    try {
      sessionStorage.setItem("maa.prtsSplashDone", "1");
    } catch (_) {
      // ignore storage error
    }
    if (instant || !splashActive) {
      splashActive = false;
      root.hidden = true;
      root.classList.remove("is-seam-flash", "is-exiting");
      return;
    }
    splashActive = false;
    if (state3d.reducedMotion) {
      root.classList.add("is-exiting");
      splashTimers.push(setTimeout(() => {
        root.hidden = true;
        root.classList.remove("is-seam-flash", "is-exiting");
      }, 220));
      return;
    }
    root.classList.add("is-seam-flash");
    resetBgOrbitZero();
    window.MaaSfx?.playHandshake?.();
    splashTimers.push(setTimeout(() => {
      root.classList.add("is-exiting");
      splashTimers.push(setTimeout(() => {
        root.hidden = true;
        root.classList.remove("is-seam-flash", "is-exiting");
      }, 500));
    }, 180));
  }

  function skipSplash() {
    finishSplash(false);
  }

  function mountSplashSeed(seedOverride) {
    const timeSeed = seedOverride
      ? { fullSeed: String(seedOverride), label: String(seedOverride).slice(-6) }
      : formatTimeSeed(new Date(), splashNonce++);
    const orbit = buildSplashOrbitSvg(timeSeed.fullSeed, getStageAspect());
    const motion = buildSplashMotionProfile(timeSeed.fullSeed, orbit.harmonicK);
    currentSplashOrbit = orbit;
    syncBackgroundOrbits(orbit);
    const orbitSvg = $("prts-splash-orbits");
    if (orbitSvg) orbitSvg.innerHTML = orbit.svgInner;
    if ($("prts-splash-seed")) $("prts-splash-seed").textContent = `${orbit.family} · ${motion.mode} // T-${timeSeed.label}`;
    if ($("prts-splash-formula")) $("prts-splash-formula").textContent = orbit.formula;
    const bc = $("prts-splash-barcode");
    if (bc) bc.innerHTML = buildSplashBarcodeSvg(`PRTS-${timeSeed.fullSeed}`, 148, 24);
    return { timeSeed, orbit, motion };
  }

  function playSplash(force, seedOverride) {
    const root = $("prts-splash");
    if (!root) return;
    if (!force) {
      try {
        const q = new URLSearchParams(window.location.search);
        if (q.get("nosplash") === "1") return;
        if (sessionStorage.getItem("maa.prtsSplashDone") === "1") return;
      } catch (_) {
        // continue
      }
    }
    clearSplashTimers();
    splashActive = true;
    root.classList.remove("is-seam-flash", "is-exiting");
    root.classList.toggle("is-reduced", !!state3d.reducedMotion);
    root.hidden = false;

    const { motion } = mountSplashSeed(seedOverride);
    updateSplashTelemetry();
    setSplashClock();
    splashClockTimer = setInterval(setSplashClock, 1000);

    if (state3d.reducedMotion) {
      const doneBeat = SPLASH_BEATS[SPLASH_BEATS.length - 1];
      applySplashStepVisuals(doneBeat, true);
      applySplashRhythm(1);
      if ($("prts-splash-decode")) $("prts-splash-decode").textContent = doneBeat.decode;
      splashTimers.push(setTimeout(() => finishSplash(false), 700));
      return;
    }

    let lastStep = 0;
    applySplashStepVisuals(SPLASH_BEATS[0], true);
    applySplashRhythm(0);
    decodeSplashText(SPLASH_BEATS[0].decode, 360);

    let prevNow = null;
    let elapsedMs = 0;
    const stepFrame = (now) => {
      if (!splashActive) {
        splashProgRaf = 0;
        return;
      }
      if (prevNow !== null) {
        elapsedMs += Math.min(34, Math.max(0, now - prevNow));
      }
      prevNow = now;
      const u = clamp01(elapsedMs / motion.durationMs);
      const p = motion.sample(u);
      applySplashRhythm(p);

      while (lastStep + 1 < SPLASH_BEATS.length && p >= SPLASH_BEATS[lastStep + 1].atProg) {
        lastStep += 1;
        const beat = SPLASH_BEATS[lastStep];
        updateSplashTelemetry();
        applySplashStepVisuals(beat, true);
        if (beat.step === 4) {
          decodeSplashText(beat.decode, 320);
        } else if ($("prts-splash-decode")) {
          if (splashDecodeRaf) {
            cancelAnimationFrame(splashDecodeRaf);
            splashDecodeRaf = 0;
          }
          $("prts-splash-decode").textContent = beat.decode;
        }
      }

      if (u < 1) {
        splashProgRaf = requestAnimationFrame(stepFrame);
      } else {
        splashProgRaf = 0;
        if (lastStep < SPLASH_BEATS.length - 1) {
          const doneBeat = SPLASH_BEATS[SPLASH_BEATS.length - 1];
          updateSplashTelemetry();
          applySplashStepVisuals(doneBeat, true);
          if ($("prts-splash-decode")) $("prts-splash-decode").textContent = doneBeat.decode;
        }
        applySplashRhythm(1);
        splashTimers.push(setTimeout(() => finishSplash(false), 320));
      }
    };
    splashProgRaf = requestAnimationFrame(stepFrame);
  }

  function previewSplashFixture(seedStr, stepIdx) {
    const root = $("prts-splash");
    if (!root) return null;
    clearSplashTimers();
    splashActive = false;
    root.classList.remove("is-seam-flash", "is-exiting");
    root.classList.toggle("is-reduced", !!state3d.reducedMotion);
    root.hidden = false;

    const info = mountSplashSeed(seedStr);
    updateSplashTelemetry();
    const idx = Math.max(0, Math.min(SPLASH_BEATS.length - 1, Number(stepIdx) || 0));
    const beat = SPLASH_BEATS[idx];
    applySplashStepVisuals(beat, true);
    applySplashRhythm(beat.prog);
    if ($("prts-splash-decode")) $("prts-splash-decode").textContent = beat.decode;
    if ($("prts-splash-clock")) {
      const hh = info.timeSeed.label.slice(0, 2);
      const mm = info.timeSeed.label.slice(2, 4);
      const ss = info.timeSeed.label.slice(4, 6);
      $("prts-splash-clock").textContent = /^\d{6}$/.test(info.timeSeed.label) ? `${hh}:${mm}:${ss}` : "15:14:02";
    }
    return { family: info.orbit.family, mode: info.motion.mode, formula: info.orbit.formula, step: idx };
  }

  // ---------------------------------------------------------------- live vision target-lock HUD (graphical confidence)
  const KIND_STAMP = {
    lock: "LOCK",
    ocr: "OCR",
    miss: "MISS",
    roi: "ROI",
    tap: "TAP",
  };

  function clamp01(v) {
    return Math.max(0, Math.min(1, Number(v) || 0));
  }

  function cleanDetName(d) {
    if (d.rawLabel) return String(d.rawLabel);
    const s = String(d.label || "").trim();
    return s
      .replace(/^(LOCK|MISS)\s*\/\/\s*(?:\d+(?:\.\d+)?\s*·\s*)?/i, "")
      .replace(/^OCR\s+(?:\d+(?:\.\d+)?\s+)?/i, "")
      .replace(/^(ROI|TAP)\s*·\s*/i, "")
      .trim() || s;
  }

  function formatDetCoords(d) {
    if (validRect(d.rect)) {
      return `${Math.round(d.rect.x)},${Math.round(d.rect.y)} · ${Math.round(d.rect.w)}×${Math.round(d.rect.h)}`;
    }
    if (Array.isArray(d.point) && d.point.length === 2) {
      return `(${Math.round(d.point[0])}, ${Math.round(d.point[1])})`;
    }
    return "—";
  }

  function sameRect(a, b) {
    return a && b && a.x === b.x && a.y === b.y && a.w === b.w && a.h === b.h;
  }

  function validRect(r) {
    return r && Number.isFinite(r.x) && Number.isFinite(r.y) && Number.isFinite(r.w) && Number.isFinite(r.h) && r.w > 0 && r.h > 0;
  }

  function extractVisionDetectionsForFrame(frameId, explicitTrace, frameW, frameH) {
    const traces = [];
    if (explicitTrace) {
      traces.push(explicitTrace);
    } else if (frameId && bridge) {
      const seen = new Set();
      const pools = [...(bridge.state.traces || []), ...(bridge.state.historyTraces?.items || [])];
      for (const t of pools) {
        if (!t || seen.has(t.seq)) continue;
        if (t.frame_id === frameId || t.stages?.pre_frame_id === frameId) {
          seen.add(t.seq);
          traces.push(t);
        }
      }
      traces.sort((a, b) => (a.seq || 0) - (b.seq || 0));
    }
    const out = [];
    const seenRects = [];
    for (const t of traces.slice(-3)) {
      const obs = t.observation || {};
      const res = obs.result || {};
      const node = t.node || "Node";
      const algo = obs.algorithm || "";

      if (validRect(obs.roi)) {
        const fullArea = frameW > 0 && frameH > 0 && obs.roi.w >= frameW * 0.96 && obs.roi.h >= frameH * 0.96;
        if (!fullArea) {
          out.push({ kind: "roi", rect: obs.roi, algo, rawLabel: node, label: `ROI · ${node}` });
        }
      }

      if (validRect(res.rect)) {
        seenRects.push(res.rect);
        const matchedTxt = obs.params?.matchedText || obs.params?.bestTemplate || "";
        const rawLabel = matchedTxt || node;
        out.push({
          kind: res.matched ? "lock" : "miss",
          rect: res.rect,
          score: res.score,
          threshold: res.threshold,
          algo,
          rawLabel,
          label: rawLabel.slice(0, 32),
        });
      }

      const regions = res.ocr?.regions || [];
      let ocrAdded = 0;
      for (const reg of regions) {
        if (ocrAdded >= 12) break;
        if (!validRect(reg?.rect)) continue;
        if (seenRects.some((sr) => sameRect(sr, reg.rect))) continue;
        seenRects.push(reg.rect);
        const txt = String(reg.text || "").trim() || "TEXT";
        out.push({
          kind: "ocr",
          rect: reg.rect,
          score: reg.score,
          threshold: null,
          algo: "OcrDetect",
          rawLabel: txt,
          label: txt.slice(0, 28),
        });
        ocrAdded += 1;
      }

      if (Array.isArray(t.action?.point) && t.action.point.length === 2) {
        const [px, py] = t.action.point;
        if (Number.isFinite(px) && Number.isFinite(py)) {
          const kindName = t.action.kind || "Click";
          out.push({
            kind: "tap",
            point: [px, py],
            algo: kindName,
            rawLabel: kindName,
            label: `TAP · ${kindName}`,
          });
        }
      }
    }
    return out;
  }

  function svgElNode(tag, attrs) {
    const el = document.createElementNS("http://www.w3.org/2000/svg", tag);
    for (const [k, v] of Object.entries(attrs)) {
      el.setAttribute(k, String(v));
    }
    return el;
  }

  const DET_PRIORITY = { lock: 0, miss: 1, ocr: 2, tap: 3, roi: 4 };

  function buildPinMap(list) {
    const map = new Map();
    let seq = 1;
    for (let i = 0; i < list.length; i++) {
      if (list[i].kind === "roi") continue;
      map.set(i, String(seq).padStart(2, "0"));
      seq += 1;
    }
    if (map.size === 0 && list.length > 0) {
      map.set(0, "01");
    }
    return map;
  }

  function renderVisionOverlay(stageEl, svgEl, labelsEl, frameW, frameH, detections, enabled, opts) {
    if (!stageEl || !svgEl || !labelsEl) return;
    svgEl.innerHTML = "";
    labelsEl.innerHTML = "";
    const list = Array.isArray(detections) ? detections : [];
    const detailed = !!opts?.detailed;
    const activeIdx = opts?.activeIdx == null ? null : Number(opts.activeIdx);
    if (!enabled || !frameW || !frameH || !list.length) {
      svgEl.setAttribute("hidden", "");
      labelsEl.setAttribute("hidden", "");
      return;
    }

    const stageW = stageEl.clientWidth;
    const stageH = stageEl.clientHeight;
    if (stageW < 8 || stageH < 8) return;

    svgEl.setAttribute("viewBox", `0 0 ${frameW} ${frameH}`);
    svgEl.setAttribute("preserveAspectRatio", "xMidYMid meet");
    svgEl.removeAttribute("hidden");
    labelsEl.removeAttribute("hidden");

    const scale = Math.min(stageW / frameW, stageH / frameH);
    const offX = (stageW - frameW * scale) * 0.5;
    const offY = (stageH - frameH * scale) * 0.5;
    const pinMap = buildPinMap(list);

    if (detailed && activeIdx != null && Number.isInteger(activeIdx) && list[activeIdx]) {
      const ad = list[activeIdx];
      let cx = null;
      let cy = null;
      if (validRect(ad.rect)) {
        cx = ad.rect.x + ad.rect.w * 0.5;
        cy = ad.rect.y + ad.rect.h * 0.5;
      } else if (Array.isArray(ad.point) && ad.point.length === 2) {
        cx = ad.point[0];
        cy = ad.point[1];
      }
      if (cx != null && cy != null) {
        const axisG = svgElNode("g", { class: "prts-vhud-axis-group" });
        axisG.appendChild(svgElNode("line", { x1: 0, y1: cy, x2: frameW, y2: cy, class: "prts-vhud-axis", "vector-effect": "non-scaling-stroke" }));
        axisG.appendChild(svgElNode("line", { x1: cx, y1: 0, x2: cx, y2: frameH, class: "prts-vhud-axis", "vector-effect": "non-scaling-stroke" }));
        svgEl.appendChild(axisG);
      }
    }

    for (let idx = 0; idx < list.length; idx++) {
      const d = list[idx];
      const pinText = pinMap.get(idx);
      const isAct = activeIdx !== null && idx === activeIdx;
      if (d.kind === "tap" && Array.isArray(d.point)) {
        const [px, py] = d.point;
        const g = svgElNode("g", { class: `prts-vhud-tap${isAct ? " prts-vhud-box-active" : ""}`, "data-det-idx": idx });
        const arm = Math.max(8, Math.round(14 / Math.max(0.25, scale)));
        g.appendChild(svgElNode("circle", { cx: px, cy: py, r: Math.round(arm * 0.65), "vector-effect": "non-scaling-stroke" }));
        g.appendChild(svgElNode("line", { x1: px - arm, y1: py, x2: px + arm, y2: py, "vector-effect": "non-scaling-stroke" }));
        g.appendChild(svgElNode("line", { x1: px, y1: py - arm, x2: px, y2: py + arm, "vector-effect": "non-scaling-stroke" }));
        svgEl.appendChild(g);
        if (pinText) {
          placeVisionPin(labelsEl, d, idx, pinText, isAct, offX + px * scale + 10, offY + py * scale + 10, stageW, stageH);
        }
        continue;
      }
      if (!validRect(d.rect)) continue;
      const { x, y, w, h } = d.rect;
      const g = svgElNode("g", { class: isAct ? "prts-vhud-box-active" : "", "data-det-idx": idx });
      if (d.kind === "roi") {
        g.appendChild(svgElNode("rect", {
          x, y, width: w, height: h,
          class: "prts-vhud-roi",
          "vector-effect": "non-scaling-stroke",
        }));
      } else if (d.kind === "ocr") {
        g.appendChild(svgElNode("rect", {
          x, y, width: w, height: h,
          class: "prts-vhud-ocr-box",
          "vector-effect": "non-scaling-stroke",
        }));
      } else if (d.kind === "miss") {
        g.appendChild(svgElNode("rect", {
          x, y, width: w, height: h,
          class: "prts-vhud-miss-box",
          "vector-effect": "non-scaling-stroke",
        }));
      } else {
        g.appendChild(svgElNode("rect", {
          x, y, width: w, height: h,
          class: "prts-vhud-lock-box",
          "vector-effect": "non-scaling-stroke",
        }));
        const b = Math.min(w * 0.35, h * 0.35, 16 / Math.max(0.25, scale));
        const dPath =
          `M ${x} ${y + b} V ${y} H ${x + b}` +
          ` M ${x + w - b} ${y} H ${x + w} V ${y + b}` +
          ` M ${x} ${y + h - b} V ${y + h} H ${x + b}` +
          ` M ${x + w - b} ${y + h} H ${x + w} V ${y + h - b}`;
        g.appendChild(svgElNode("path", {
          d: dPath,
          class: "prts-vhud-lock-bracket",
          "vector-effect": "non-scaling-stroke",
        }));
        const tk = Math.max(4, Math.round(6 / Math.max(0.25, scale)));
        const mx = x + w * 0.5;
        const my = y + h * 0.5;
        const tickPath =
          `M ${mx} ${y - tk} V ${y}` +
          ` M ${mx} ${y + h} V ${y + h + tk}` +
          ` M ${x - tk} ${my} H ${x}` +
          ` M ${x + w} ${my} H ${x + w + tk}`;
        g.appendChild(svgElNode("path", {
          d: tickPath,
          class: "prts-vhud-tick",
          "vector-effect": "non-scaling-stroke",
        }));
        if (detailed) {
          const sq = Math.max(3, Math.round(4 / Math.max(0.25, scale)));
          g.appendChild(svgElNode("rect", {
            x: x - sq * 0.5,
            y: y - sq * 0.5,
            width: sq,
            height: sq,
            class: "prts-vhud-anchor",
          }));
        }
      }
      svgEl.appendChild(g);

      if (pinText) {
        let tx = offX + x * scale;
        let ty = offY + y * scale - 18;
        if (ty < 2) ty = offY + (y + h) * scale + 2;
        if (ty + 18 > stageH - 2) ty = Math.max(2, offY + y * scale + 2);
        placeVisionPin(labelsEl, d, idx, pinText, isAct, tx, ty, stageW, stageH);
      }
    }
  }

  function placeVisionPin(container, d, idx, pinText, isAct, rawX, rawY, stageW, stageH) {
    const kind = d.kind || "lock";
    const kindCls = kind === "ocr" ? "is-ocr" : kind === "miss" ? "is-miss" : kind === "roi" ? "is-roi" : kind === "tap" ? "is-tap" : "";
    const pin = document.createElement("span");
    pin.className = `prts-vhud-pin ${kindCls}${isAct ? " is-active" : ""}`.trim();
    pin.dataset.detIdx = String(idx);
    pin.textContent = pinText;
    container.appendChild(pin);
    const pw = pin.offsetWidth || 20;
    const ph = pin.offsetHeight || 16;
    const x = Math.max(2, Math.min(Math.max(2, stageW - pw - 2), Math.round(rawX)));
    const y = Math.max(2, Math.min(Math.max(2, stageH - ph - 2), Math.round(rawY)));
    pin.style.transform = `translate3d(${x}px, ${y}px, 0px)`;
  }

  function setActiveMonitorDet(idx) {
    const active = idx == null ? null : String(idx);
    const svg = $("daily-vision-svg");
    const labels = $("daily-vision-labels");
    const strip = $("daily-vision-strip");
    if (svg) {
      svg.querySelectorAll("[data-det-idx]").forEach((el) => {
        el.classList.toggle("prts-vhud-box-active", active !== null && el.getAttribute("data-det-idx") === active);
      });
    }
    if (labels) {
      labels.querySelectorAll("[data-det-idx]").forEach((el) => {
        el.classList.toggle("is-active", active !== null && el.dataset.detIdx === active);
      });
    }
    if (strip) {
      strip.querySelectorAll("[data-det-idx]").forEach((el) => {
        el.classList.toggle("is-active", active !== null && el.dataset.detIdx === active);
      });
    }
  }

  function renderMonitorVisionStrip() {
    const strip = $("daily-vision-strip");
    if (!strip) return;
    const dets = previewData?.detections || [];
    if (!visionHudEnabled || !dets.length) {
      strip.hidden = true;
      strip.innerHTML = "";
      return;
    }
    const pinMap = buildPinMap(dets);
    let indexed = dets.map((d, idx) => ({ d, idx, pin: pinMap.get(idx) || "--" }));
    const nonRoi = indexed.filter((x) => x.d.kind !== "roi");
    if (nonRoi.length > 0) indexed = nonRoi;
    indexed.sort((a, b) => (DET_PRIORITY[a.d.kind] ?? 9) - (DET_PRIORITY[b.d.kind] ?? 9) || a.idx - b.idx);
    const rows = indexed.slice(0, 4);

    strip.innerHTML = "";
    strip.hidden = false;
    for (const item of rows) {
      const { d, idx, pin } = item;
      const kind = d.kind || "lock";
      const kindCls = kind === "ocr" ? "is-ocr" : kind === "miss" ? "is-miss" : kind === "roi" ? "is-roi" : kind === "tap" ? "is-tap" : "";

      const row = document.createElement("div");
      row.className = "prts-vstrip-row";
      row.dataset.detIdx = String(idx);

      const idxEl = document.createElement("span");
      idxEl.className = "prts-vstrip-idx";
      idxEl.textContent = pin;

      const stamp = document.createElement("span");
      stamp.className = `prts-vhud-kind ${kindCls}`.trim();
      stamp.textContent = KIND_STAMP[kind] || "LOCK";

      const name = document.createElement("span");
      name.className = "prts-vstrip-name";
      name.textContent = cleanDetName(d);

      row.appendChild(idxEl);
      row.appendChild(stamp);
      row.appendChild(name);

      const hasScore = typeof d.score === "number" && Number.isFinite(d.score);
      if (hasScore) {
        const meter = document.createElement("div");
        meter.className = "prts-vstrip-meter";
        const track = document.createElement("div");
        track.className = "prts-vstrip-track";
        const fill = document.createElement("div");
        fill.className = `prts-vstrip-fill ${kindCls === "is-ocr" ? "is-ocr" : kindCls === "is-miss" ? "is-miss" : ""}`.trim();
        fill.style.transform = `scaleX(${clamp01(d.score).toFixed(3)})`;
        track.appendChild(fill);
        if (typeof d.threshold === "number" && Number.isFinite(d.threshold) && d.threshold > 0 && d.threshold < 1) {
          const thr = document.createElement("span");
          thr.className = "prts-vstrip-thr";
          thr.style.left = `${(d.threshold * 100).toFixed(1)}%`;
          track.appendChild(thr);
        }
        const ticks = document.createElement("div");
        ticks.className = "prts-vstrip-ticks";
        meter.appendChild(track);
        meter.appendChild(ticks);
        row.appendChild(meter);

        const pct = document.createElement("span");
        pct.className = "prts-vstrip-pct";
        pct.textContent = `${(d.score * 100).toFixed(1)}%`;
        row.appendChild(pct);
      } else {
        const coord = document.createElement("span");
        coord.className = "prts-vstrip-coord";
        coord.textContent = formatDetCoords(d);
        row.appendChild(coord);
      }
      strip.appendChild(row);
    }
  }

  function defaultLightboxDetIndex(dets) {
    if (!Array.isArray(dets) || !dets.length) return null;
    const lockIdx = dets.findIndex((d) => d.kind === "lock");
    if (lockIdx >= 0) return lockIdx;
    const nonRoiIdx = dets.findIndex((d) => d.kind !== "roi");
    return nonRoiIdx >= 0 ? nonRoiIdx : 0;
  }

  function updateLightboxHero(idx) {
    const dets = lightboxData?.detections || [];
    const d = idx != null ? dets[idx] : null;
    if (!d) return;
    const pinMap = buildPinMap(dets);
    const kind = d.kind || "lock";
    const kindCls = kind === "ocr" ? "is-ocr" : kind === "miss" ? "is-miss" : kind === "roi" ? "is-roi" : kind === "tap" ? "is-tap" : "";

    if ($("lb-hero-idx")) $("lb-hero-idx").textContent = pinMap.get(idx) || "--";
    if ($("lb-hero-kind")) {
      $("lb-hero-kind").className = `prts-vhud-kind ${kindCls}`.trim();
      $("lb-hero-kind").textContent = KIND_STAMP[kind] || "LOCK";
    }
    if ($("lb-hero-name")) $("lb-hero-name").textContent = cleanDetName(d);

    const hasScore = typeof d.score === "number" && Number.isFinite(d.score);
    const fill = $("lb-hero-bar-fill");
    const head = $("lb-hero-bar-head");
    const thr = $("lb-hero-bar-thr");
    if (hasScore) {
      const ratio = clamp01(d.score);
      if ($("lb-hero-pct")) $("lb-hero-pct").textContent = (d.score * 100).toFixed(1);
      if ($("lb-hero-unit")) $("lb-hero-unit").textContent = "%";
      if (fill) {
        fill.className = `prts-rlbar-fill ${kind === "ocr" ? "is-ocr" : kind === "miss" ? "is-miss" : ""}`.trim();
        fill.style.transform = `scaleX(${ratio.toFixed(3)})`;
      }
      if (head) {
        head.hidden = false;
        head.style.left = `${(ratio * 100).toFixed(1)}%`;
      }
      if (thr) {
        if (typeof d.threshold === "number" && Number.isFinite(d.threshold) && d.threshold > 0 && d.threshold < 1) {
          thr.hidden = false;
          thr.style.left = `${(d.threshold * 100).toFixed(1)}%`;
        } else {
          thr.hidden = true;
        }
      }
    } else {
      if ($("lb-hero-pct")) $("lb-hero-pct").textContent = kind === "tap" ? "CLICK" : "ROI";
      if ($("lb-hero-unit")) $("lb-hero-unit").textContent = kind === "tap" ? "PT" : "ZONE";
      if (fill) {
        fill.className = "prts-rlbar-fill is-neutral";
        fill.style.transform = "scaleX(0)";
      }
      if (head) head.hidden = true;
      if (thr) thr.hidden = true;
    }

    if ($("lb-hero-bbox")) $("lb-hero-bbox").textContent = formatDetCoords(d);
    if ($("lb-hero-algo")) $("lb-hero-algo").textContent = d.algo || (kind === "ocr" ? "OcrDetect" : kind === "tap" ? "Input" : "Match");
    if ($("lb-hero-thr")) {
      if (typeof d.threshold === "number" && Number.isFinite(d.threshold) && d.threshold > 0) {
        const verdict = hasScore ? (d.score >= d.threshold ? "PASS" : "LOW") : "SET";
        $("lb-hero-thr").textContent = `≥ ${(d.threshold * 100).toFixed(1)}% · ${verdict}`;
      } else {
        $("lb-hero-thr").textContent = hasScore ? "NO THRESHOLD" : "READ-ONLY";
      }
    }
  }

  function setActiveLightboxDet(idx) {
    const dets = lightboxData?.detections || [];
    const parsed = idx == null ? null : Number(idx);
    const valid = parsed != null && Number.isInteger(parsed) && parsed >= 0 && parsed < dets.length ? parsed : null;
    if (valid !== null) activeLightboxIdx = valid;
    const active = activeLightboxIdx;
    if (active != null) updateLightboxHero(active);

    const list = $("lightbox-det-list");
    if (list) {
      list.querySelectorAll("[data-det-idx]").forEach((el) => {
        el.classList.toggle("is-active", active !== null && Number(el.dataset.detIdx) === active);
      });
    }
    if (lightboxData) {
      renderVisionOverlay(
        $("lightbox-frame-wrap"),
        $("lightbox-vision-svg"),
        $("lightbox-vision-labels"),
        lightboxData.width,
        lightboxData.height,
        lightboxData.detections,
        visionHudEnabled,
        { detailed: true, activeIdx: active },
      );
    }
  }

  function renderLightboxDossier() {
    const body = $("lightbox-body");
    const dossier = $("lightbox-dossier");
    const listEl = $("lightbox-det-list");
    const countEl = $("lightbox-dock-count");
    const bc = $("lightbox-dock-barcode");
    const scaleDim = $("lightbox-scale-dim");
    if (scaleDim && lightboxData) {
      scaleDim.textContent = `${lightboxData.width}×${lightboxData.height} PX`;
    }
    if (!dossier || !listEl) return;
    const dets = lightboxData?.detections || [];
    if (!visionHudEnabled || !dets.length) {
      dossier.hidden = true;
      if (body) body.classList.add("is-solo");
      listEl.innerHTML = "";
      return;
    }
    dossier.hidden = false;
    if (body) body.classList.remove("is-solo");
    if (countEl) countEl.textContent = String(dets.length);
    if (bc && !bc.innerHTML) bc.innerHTML = buildSplashBarcodeSvg("RHODES-SPECIMEN-OPTICS", 280, 16);

    if (activeLightboxIdx == null || activeLightboxIdx >= dets.length) {
      activeLightboxIdx = defaultLightboxDetIndex(dets);
    }

    const pinMap = buildPinMap(dets);
    listEl.innerHTML = "";
    dets.forEach((d, idx) => {
      const kind = d.kind || "lock";
      const kindCls = kind === "ocr" ? "is-ocr" : kind === "miss" ? "is-miss" : kind === "roi" ? "is-roi" : kind === "tap" ? "is-tap" : "";
      const li = document.createElement("li");
      li.className = `prts-lb-idx-row${idx === activeLightboxIdx ? " is-active" : ""}`;
      li.dataset.detIdx = String(idx);
      li.tabIndex = 0;

      const mk = document.createElement("span");
      mk.className = `prts-lb-idx-mk ${kindCls}`.trim();
      const no = document.createElement("span");
      no.className = "prts-lb-idx-no";
      no.textContent = pinMap.get(idx) || "--";
      const name = document.createElement("span");
      name.className = "prts-lb-idx-name";
      name.textContent = cleanDetName(d);
      const val = document.createElement("span");
      val.className = "prts-lb-idx-val";
      val.textContent = typeof d.score === "number" && Number.isFinite(d.score)
        ? `${(d.score * 100).toFixed(1)}%`
        : (KIND_STAMP[kind] || "ROI");
      const bar = document.createElement("span");
      bar.className = "prts-lb-idx-bar";

      li.appendChild(mk);
      li.appendChild(no);
      li.appendChild(name);
      li.appendChild(val);
      li.appendChild(bar);
      listEl.appendChild(li);
    });

    if (activeLightboxIdx != null) updateLightboxHero(activeLightboxIdx);
  }

  function refreshPreviewOverlay() {
    if (!previewData) {
      renderVisionOverlay($("daily-preview-stage"), $("daily-vision-svg"), $("daily-vision-labels"), 0, 0, [], false, { detailed: false });
      renderMonitorVisionStrip();
      return;
    }
    renderVisionOverlay(
      $("daily-preview-stage"),
      $("daily-vision-svg"),
      $("daily-vision-labels"),
      previewData.width,
      previewData.height,
      previewData.detections,
      visionHudEnabled,
      { detailed: false },
    );
    renderMonitorVisionStrip();
  }

  function refreshLightboxOverlay() {
    const dlg = $("frame-lightbox");
    if (!dlg?.open || !lightboxData) {
      activeLightboxIdx = null;
      renderVisionOverlay($("lightbox-frame-wrap"), $("lightbox-vision-svg"), $("lightbox-vision-labels"), 0, 0, [], false, { detailed: true });
      renderLightboxDossier();
      return;
    }
    const dets = lightboxData.detections || [];
    if (activeLightboxIdx == null || activeLightboxIdx >= dets.length) {
      activeLightboxIdx = defaultLightboxDetIndex(dets);
    }
    const sumEl = $("lightbox-vision-summary");
    if (sumEl) {
      sumEl.hidden = dets.length === 0;
      sumEl.textContent = dets.length > 0 ? `${dets.length} TARGETS` : "";
    }
    renderVisionOverlay(
      $("lightbox-frame-wrap"),
      $("lightbox-vision-svg"),
      $("lightbox-vision-labels"),
      lightboxData.width,
      lightboxData.height,
      dets,
      visionHudEnabled,
      { detailed: true, activeIdx: activeLightboxIdx },
    );
    renderLightboxDossier();
  }

  function setVisionHudEnabled(on) {
    visionHudEnabled = !!on;
    saveBoolPref("maa.visionHud", visionHudEnabled);
    if ($("daily-toggle-vision-hud")) $("daily-toggle-vision-hud").checked = visionHudEnabled;
    if ($("lightbox-toggle-vision-hud")) $("lightbox-toggle-vision-hud").checked = visionHudEnabled;
    refreshPreviewOverlay();
    refreshLightboxOverlay();
  }

  function findLatestTraceWithVision() {
    const pools = [...(bridge?.state?.traces || []), ...(bridge?.state?.historyTraces?.items || [])];
    pools.sort((a, b) => (a.seq || 0) - (b.seq || 0));
    for (let i = pools.length - 1; i >= 0; i--) {
      const t = pools[i];
      if (!t?.frame_id) continue;
      if (
        validRect(t.observation?.result?.rect) ||
        (t.observation?.result?.ocr?.regions || []).some((r) => validRect(r?.rect)) ||
        validRect(t.observation?.roi)
      ) {
        return t;
      }
    }
    return null;
  }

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
    if (bc) bc.innerHTML = buildSplashBarcodeSvg(`DEBRIEF-${rid}`);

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
    if (type === "StartUp") return "start_game_enabled=false";
    return "默认安全参数";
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

      const fightPanel = def.isFight && checked
        ? `<div class="prts-fight-params" data-fight-panel="1">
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
          ${fightPanel}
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
    copyDisabled("daily-btn-connect", "btn-connect");
    copyDisabled("daily-btn-disconnect", "btn-disconnect");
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
      enqueueBtn.disabled = !bridge.state.daemon?.connected || running || bridge.state.busy || !bridge.canWrite() || selectedCount === 0;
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
    if ($("daily-sanity-cur")) $("daily-sanity-cur").textContent = sanity ? sanity.current : "—";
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
      if (!items.length) {
        actEl.innerHTML = `<li class="prts-empty-note">暂无记录</li>`;
      } else {
        actEl.innerHTML = items.map((ev) => {
          const d = ev.data || {};
          let text = ev.kind;
          if (ev.kind === "run.started" || ev.kind === "task.started") {
            text = `开始 ${d.task_type || "任务"}`;
          } else if (ev.kind === "run.finished" || ev.kind === "task.finished") {
            text = `结束：${bridge.LABELS[d.status] || d.status || "?"}${d.failed_reason_code ? ` (${d.failed_reason_code})` : ""}`;
          } else if (ev.kind === "connection.changed") {
            text = `设备 ${d.connected ? "已连接" : "已断开"}`;
          }
          return `<li class="prts-activity-item">
            <span class="prts-activity-text" title="${esc(text)}">${esc(text)}</span>
            <span class="prts-mono">${esc(bridge.fmtTime(ev.ts))}</span>
          </li>`;
        }).join("");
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
      traceBtn.disabled = !bridge.state.daemon?.connected || !findLatestTraceWithVision() || previewPending;
    }
    if (modeBadge && !previewData) {
      modeBadge.textContent = bridge.canWrite() ? "控制权抓帧" : "只读待机";
    }
  }

  function applyPreviewFrame(frame, modeLabel, base64Png, detections) {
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
        : extractVisionDetectionsForFrame(frame.frame_id, null, fw, fh),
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
    if ($("daily-monitor-tag")) $("daily-monitor-tag").textContent = "PRTS // LIVE FEED";
    if ($("daily-preview-mode")) $("daily-preview-mode").textContent = modeLabel;
    if ($("daily-preview-id")) $("daily-preview-id").textContent = `帧号：${frame.frame_id}`;
    if ($("daily-preview-dim")) $("daily-preview-dim").textContent = `${fw}×${fh}`;
    if ($("daily-preview-time")) $("daily-preview-time").textContent = previewData.ts;
    state3d.hasLiveImage = true;
    applyPerspectiveTransforms(true);
    refreshPreviewOverlay();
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
    const modeLabel = method === "trace.frame"
      ? "识别帧"
      : method === "core.screenshot"
        ? "控制权 core"
        : "只读 observe";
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
      const dets = extractVisionDetectionsForFrame(info.frame_id || frame.frame_id, explicitTrace, fw, fh);
      applyPreviewFrame(
        { frame_id: info.frame_id || frame.frame_id, width: fw, height: fh },
        modeLabel,
        info.bytes_base64,
        dets,
      );
    } catch (e) {
      setPreviewStatus(`预览加载失败：${bridge.errText(e)}`, true);
    }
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
    const t = findLatestTraceWithVision();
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
    activeLightboxIdx = defaultLightboxDetIndex(dets);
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
      requestAnimationFrame(() => refreshLightboxOverlay());
    } else {
      img.onload = () => {
        if (!dims?.width && img.naturalWidth > 0) lightboxData.width = img.naturalWidth;
        if (!dims?.height && img.naturalHeight > 0) lightboxData.height = img.naturalHeight;
        refreshLightboxOverlay();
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
      const dets = extractVisionDetectionsForFrame(frameId, explicitTrace || null, fw, fh);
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
    const defs = DAILY_TASKS.filter((d) => selected.has(d.type) && isImplemented(d.type));
    const items = [];
    const grantMap = new Map();
    const safeNames = [];

    for (const def of defs) {
      const params = readTaskParams(def);
      items.push({ def, params });
      if (!def.capability) {
        safeNames.push(def.name);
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
    confirmBtn.disabled = !!preflightState.hasBlockers || queueBlocked;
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

    const hasBlockers = !daemonOk || !connOk || !!otherOwner;
    preflightState = { ...plan, hasBlockers };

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
        .map((it, idx) => `<li><span class="prts-mono">${idx + 1}.</span> ${esc(it.def.name)} <span class="prts-dim">(${esc(it.def.type)} · ${esc(formatTaskParamSummary(it.def.type, it.params))})</span></li>`)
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
    $("daily-btn-refresh-win")?.addEventListener("click", () => $("btn-refresh-windows")?.click());
    $("daily-btn-connect")?.addEventListener("click", () => $("btn-connect")?.click());
    $("daily-btn-disconnect")?.addEventListener("click", () => $("btn-disconnect")?.click());
    $("daily-btn-probe")?.addEventListener("click", () => $("btn-probe")?.click());
    $("daily-btn-pause")?.addEventListener("click", () => $("btn-pause")?.click());
    $("daily-btn-resume")?.addEventListener("click", () => $("btn-resume")?.click());
    $("daily-btn-stop")?.addEventListener("click", () => $("btn-stop")?.click());
    $("daily-btn-replay-splash")?.addEventListener("click", () => playSplash(true));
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
      if (e.target.id === "daily-gf-auto") syncFightInputsToLegacy(e.target);
    });
    $("daily-task-list")?.addEventListener("input", (e) => {
      if (["daily-gf-stage", "daily-gf-runs", "daily-gf-min-sanity"].includes(e.target.id)) {
        syncFightInputsToLegacy(e.target);
      }
    });

    $("daily-btn-enqueue-only")?.addEventListener("click", () => void enqueueOnly());
    $("daily-btn-preflight")?.addEventListener("click", () => openPreflightDialog());
    $("daily-btn-capture")?.addEventListener("click", () => void capturePreview());
    $("daily-btn-load-trace-frame")?.addEventListener("click", () => void loadLatestTraceFrame());

    const dailyHudChk = $("daily-toggle-vision-hud");
    const lbHudChk = $("lightbox-toggle-vision-hud");
    if (dailyHudChk) {
      dailyHudChk.checked = visionHudEnabled;
      dailyHudChk.addEventListener("change", () => setVisionHudEnabled(dailyHudChk.checked));
    }
    if (lbHudChk) {
      lbHudChk.checked = visionHudEnabled;
      lbHudChk.addEventListener("change", () => setVisionHudEnabled(lbHudChk.checked));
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
    $("prts-splash-skip")?.addEventListener("click", () => skipSplash());
    window.addEventListener("keydown", (e) => {
      if (!splashActive) return;
      if (e.key === "Escape" || e.key === " " || e.key === "Enter") {
        e.preventDefault();
        skipSplash();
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
      if (e.target.name === "pf-queue-action") updatePreflightConfirmDisabled();
    });
    $("pf-btn-confirm")?.addEventListener("click", () => void executePreflight());

    // Monitor confidence strip hover cross-highlight
    const vstrip = $("daily-vision-strip");
    if (vstrip) {
      vstrip.addEventListener("mouseover", (e) => {
        const row = e.target.closest("[data-det-idx]");
        setActiveMonitorDet(row ? row.dataset.detIdx : null);
      });
      vstrip.addEventListener("mouseleave", () => setActiveMonitorDet(null));
    }

    // Lightbox events (focus trap + focus restore + hover/click dossier sync, zero RPC)
    const lbDlg = $("frame-lightbox");
    const lbDetList = $("lightbox-det-list");
    if (lbDetList) {
      lbDetList.addEventListener("mouseover", (e) => {
        const row = e.target.closest("[data-det-idx]");
        if (row) setActiveLightboxDet(row.dataset.detIdx);
      });
      lbDetList.addEventListener("click", (e) => {
        const row = e.target.closest("[data-det-idx]");
        if (row) setActiveLightboxDet(row.dataset.detIdx);
      });
      lbDetList.addEventListener("keydown", (e) => {
        if (e.key === "Enter" || e.key === " ") {
          const row = e.target.closest("[data-det-idx]");
          if (row) {
            e.preventDefault();
            setActiveLightboxDet(row.dataset.detIdx);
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
      refreshLightboxOverlay();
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
      refitOrbitCurvesOnResize();
      refreshPreviewOverlay();
      refreshLightboxOverlay();
    });
    if (typeof ResizeObserver === "function") {
      if ($("daily-preview-stage")) {
        previewResizeObserver = new ResizeObserver(() => refreshPreviewOverlay());
        previewResizeObserver.observe($("daily-preview-stage"));
      }
      if ($("lightbox-frame-wrap")) {
        lightboxResizeObserver = new ResizeObserver(() => refreshLightboxOverlay());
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
    }
    if (splashActive) updateSplashTelemetry();
    syncConnBar();
    syncRunBannerAndActions();
    syncStatusAndGrants();
    syncPreviewControls();
    checkStandaloneDebrief();
    void tickSession();
  }

  function init(desktopBridge) {
    if (initialized) return;
    bridge = desktopBridge;
    initialized = true;
    bindEvents();
    renderTaskList();
    sync();
    applyPerspectiveTransforms(false);
    playSplash(false);
    if (!currentSplashOrbit) {
      const ts = formatTimeSeed(new Date(), splashNonce++);
      currentSplashOrbit = buildSplashOrbitSvg(ts.fullSeed, getStageAspect());
      syncBackgroundOrbits(currentSplashOrbit);
    }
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
    refreshPreviewOverlay();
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
    syncBgOrbitPhase,
    getCurrentOrbitMeta,
    onFrameCaptured,
    previewFrameById,
    setLivePreviewState,
    setDepthPreviewOffset,
    setGrantsFixture,
    showDebriefFixture,
    setVisionHudEnabled,
    applyPerspectiveTransforms,
    openLightbox,
    setActiveLightboxDet,
    openPreflightDialog,
    playSplash,
    previewSplashFixture,
    skipSplash,
  };
})();
