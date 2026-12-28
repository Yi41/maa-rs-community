// maa-desktop — PRTS Engineering Telemetry Workbench (Debug Ops View).
// Pure classic JS (no build step). Zero RPC overrides; read-only telemetry observer.
(function () {
  "use strict";

  const $ = (id) => document.getElementById(id);
  let bridge = null;
  let initialized = false;

  function clamp01(v) {
    return Math.max(0, Math.min(1, Number(v) || 0));
  }

  function percentile(sorted, p) {
    if (!sorted.length) return null;
    const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil(p * sorted.length) - 1));
    return sorted[idx];
  }

  const LAYER_MASS = [
    { key: "far", alpha: 0.08 },
    { key: "optics", alpha: 0.11 },
    { key: "base", alpha: 0.14 },
    { key: "sheen", alpha: 0.17 },
    { key: "fore", alpha: 0.20 },
  ];
  const INERTIA_EPS = 0.0008;
  const reducedMotionQuery = window.matchMedia
    ? window.matchMedia("(prefers-reduced-motion: reduce)")
    : { matches: false, addEventListener: null };

  const state3d = {
    enabled: true,
    focused: typeof document.hasFocus === "function" ? document.hasFocus() : true,
    hidden: !!document.hidden,
    reducedMotion: !!reducedMotionQuery.matches,
    running: false,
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
  let pointerListenerAttached = false;
  let lastGlobalFlatten = null;

  function pad4(n) {
    return String(Math.max(0, Math.min(9999, Math.round(n)))).padStart(4, "0");
  }

  function shouldFlatten() {
    if (state3d.previewOverride) return false;
    const ws = $("debug-workspace");
    return (
      !state3d.enabled ||
      !state3d.focused ||
      state3d.hidden ||
      state3d.reducedMotion ||
      state3d.running ||
      !ws ||
      !!ws.hidden
    );
  }

  function zeroAllMasses() {
    for (const m of Object.values(state3d.mass)) {
      m.x = 0;
      m.y = 0;
    }
  }

  function setSmoothFlatten(el, active) {
    if (!el) return;
    if (state3d.reducedMotion) {
      el.classList.remove("is-smooth-flatten");
      return;
    }
    el.classList.toggle("is-smooth-flatten", !!active);
  }

  function applyDepthTransforms(smoothTransition) {
    const planeFar = $("dbg-plane-far");
    const planeOptics = $("dbg-plane-optics");
    const bases = Array.from(document.querySelectorAll('[data-dbg-base="1"]'));
    const sheens = Array.from(document.querySelectorAll('[data-dbg-sheen="1"]'));
    const foreCorners = $("dbg-foreglass-corners");
    const railTop = $("dbg-rail-top");
    const railLeft = $("dbg-rail-left");
    const railRight = $("dbg-rail-right");
    const vernierX = $("dbg-vernier-x");
    const vernierY = $("dbg-vernier-y");
    const vernierY2 = $("dbg-vernier-y2");
    const coordsEl = $("dbg-sight-coords");
    const ws = $("debug-workspace");
    if (ws) {
      const pausedAnim = !state3d.previewOverride && (!state3d.focused || state3d.hidden || !!ws.hidden);
      ws.classList.toggle("is-paused-anim", pausedAnim);
      ws.classList.toggle("is-task-running", state3d.running);
    }

    const flat = shouldFlatten();
    const smoothAll = !state3d.previewOverride && (smoothTransition || lastGlobalFlatten !== flat);
    for (const el of [planeFar, planeOptics, ...bases, ...sheens, foreCorners, vernierX, vernierY, vernierY2]) {
      setSmoothFlatten(el, smoothAll);
    }
    lastGlobalFlatten = flat;

    if (flat) {
      if (state3d.rafId) {
        cancelAnimationFrame(state3d.rafId);
        state3d.rafId = 0;
      }
      state3d.targetX = 0;
      state3d.targetY = 0;
      zeroAllMasses();
      if (planeFar) planeFar.style.transform = "translate3d(0px, 0px, 0px)";
      if (planeOptics) planeOptics.style.transform = "translate3d(0px, 0px, 0px)";
      for (const el of bases) el.style.transform = "translate3d(0px, 0px, 0px)";
      for (const el of sheens) {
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
        coordsEl.textContent = state3d.running ? "CH-02 // RUNNING" : "CH-02 // LOCKED";
      }
    } else {
      const { far, optics, base, sheen, fore } = state3d.mass;
      if (planeFar) planeFar.style.transform = `translate3d(${(-far.x * 16).toFixed(2)}px, ${(-far.y * 9).toFixed(2)}px, 0px)`;
      if (planeOptics) planeOptics.style.transform = `translate3d(${(-optics.x * 10).toFixed(2)}px, ${(-optics.y * 5.5).toFixed(2)}px, 0px)`;
      for (const el of bases) el.style.transform = `translate3d(${(-base.x * 4).toFixed(2)}px, ${(-base.y * 2.5).toFixed(2)}px, 0px)`;
      for (const el of sheens) {
        el.classList.remove("is-sheen-off");
        el.style.transform = `translate3d(${(sheen.x * 18).toFixed(2)}px, ${(sheen.y * 8).toFixed(2)}px, 0px)`;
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
      if (coordsEl) {
        coordsEl.textContent = `CH-02 // X ${pad4(state3d.clientX)} · Y ${pad4(state3d.clientY)} · Z+2`;
      }
    }
    syncPointerListener();
  }

  function stepParallaxFrame() {
    state3d.rafId = 0;
    if (shouldFlatten()) {
      applyDepthTransforms(true);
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
    applyDepthTransforms(false);
    if (moving) state3d.rafId = requestAnimationFrame(stepParallaxFrame);
  }

  function onPointerMove(e) {
    if (shouldFlatten()) return;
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

  function syncPointerListener() {
    const need = !shouldFlatten() && !state3d.previewOverride;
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
    applyDepthTransforms(false);
  }

  function renderRackInterlock() {
    const wrap = $("dbg-r0-wrap");
    const modeEl = $("dbg-r0-mode");
    const el = $("dbg-r0-lamp");
    if (!bridge) return;
    const armed = !!bridge.canWrite();
    if (wrap) wrap.classList.toggle("is-armed", armed);
    if (modeEl) modeEl.textContent = armed ? "ARMED" : "READ-ONLY";
    if (!el) return;
    const daemonOk = !!bridge.state.daemon?.connected;
    const a = bridge.state.authority;
    const st = bridge.state.status?.state || "unknown";
    if (!daemonOk || a?.kill_switch || st === "error") {
      el.className = "dbg-lamp is-err";
    } else if (st === "running" || a?.direct_input) {
      el.className = "dbg-lamp is-live";
    } else if (armed) {
      el.className = "dbg-lamp is-ok";
    } else if (a?.owner && a.owner !== "gui") {
      el.className = "dbg-lamp is-warn";
    } else {
      el.className = "dbg-lamp";
    }
  }

  function renderLinkCell() {
    const valEl = $("dbg-wb-link");
    const subEl = $("dbg-wb-link-sub");
    if (!valEl || !subEl || !bridge) return;
    const daemonOk = !!bridge.state.daemon?.connected;
    const st = bridge.state.status?.state || "unknown";
    const conn = bridge.state.status?.connection;
    const a = bridge.state.authority;

    if (!daemonOk) {
      valEl.textContent = "OFFLINE";
      subEl.textContent = "等待 maad 守护进程";
      return;
    }
    if (st === "running") valEl.textContent = "RUNNING";
    else if (st === "paused") valEl.textContent = "PAUSED";
    else if (st === "error") valEl.textContent = "FAULT";
    else if (conn?.connected || st === "connected") valEl.textContent = "ONLINE";
    else valEl.textContent = "IDLE";

    const rawAddr = conn?.address ? String(conn.address) : "";
    const addr = rawAddr ? rawAddr.replace(/^pc_window:/i, "") : "未连接";
    const dev = conn?.device?.width && conn?.device?.height ? ` · ${conn.device.width}×${conn.device.height}` : "";
    const lease = bridge.canWrite()
      ? `GUI #${a?.epoch ?? "?"}`
      : a?.owner
        ? `${a.owner}`
        : "只读";
    subEl.textContent = `${addr}${dev} · ${lease}`;
    subEl.title = `${conn?.provider ? `${conn.provider}:` : ""}${rawAddr || "未连接"}${dev} · ${lease}`;
  }

  function renderScopeSvg(rows) {
    const svg = $("dbg-wb-scope-svg");
    const meta = $("dbg-wb-scope-meta");
    if (!svg || !bridge) return;
    const selectedSeq = bridge.state.selectedTraceSeq;
    const recent = rows.slice(-24);
    const W = 240;
    const H = 32;
    const parts = [
      `<line x1="0" y1="8" x2="${W}" y2="8" class="dbg-scope-grid"/>`,
      `<line x1="0" y1="16" x2="${W}" y2="16" class="dbg-scope-grid"/>`,
      `<line x1="0" y1="24" x2="${W}" y2="24" class="dbg-scope-grid"/>`,
    ];

    if (!recent.length) {
      svg.innerHTML = parts.join("");
      if (meta) meta.textContent = "NO SAMPLES";
      return;
    }

    const latencies = recent.map((t) => {
      const v = Number(t?.observation?.elapsed_ms);
      return Number.isFinite(v) && v >= 0 ? v : 0;
    });
    const nonZero = latencies.filter((v) => v > 0);
    const maxLat = Math.max(10, ...latencies);
    const meanLat = nonZero.length
      ? nonZero.reduce((acc, v) => acc + v, 0) / nonZero.length
      : 0;

    if (meanLat > 0) {
      const my = Math.max(3, Math.min(H - 3, H - (meanLat / maxLat) * (H - 6) - 2));
      parts.push(`<line x1="0" y1="${my.toFixed(1)}" x2="${W}" y2="${my.toFixed(1)}" class="dbg-scope-mean"/>`);
    }

    const slotW = W / Math.max(1, recent.length);
    const barW = Math.max(3, Math.min(10, slotW - 2));
    for (let i = 0; i < recent.length; i++) {
      const t = recent[i];
      const lat = latencies[i];
      const bh = Math.max(3, (lat / maxLat) * (H - 7));
      const x = i * slotW + (slotW - barW) * 0.5;
      const y = H - 2 - bh;
      const outcome = t?.decision?.outcome || "";
      const isErr = outcome === "error" || (t?.action && t.action.ok === false);
      const isAct = t.seq === selectedSeq;
      const cls = isAct
        ? "dbg-bar-active"
        : isErr
          ? "dbg-bar-err"
          : outcome === "matched"
            ? "dbg-bar-ok"
            : "dbg-bar-miss";
      const tip = `#${t.seq} ${t.node || ""} · ${Math.round(lat)} ms`;
      parts.push(
        `<g class="dbg-scope-bar" data-scope-seq="${t.seq}">` +
        `<title>${bridge.esc(tip)}</title>` +
        `<rect x="${x.toFixed(1)}" y="${y.toFixed(1)}" width="${barW.toFixed(1)}" height="${bh.toFixed(1)}" class="${cls}"/>` +
        (isAct
          ? `<rect x="${(x + barW * 0.5 - 2).toFixed(1)}" y="${Math.max(0, y - 3).toFixed(1)}" width="4" height="2" class="dbg-bar-active"/>`
          : "") +
        `</g>`,
      );
    }

    svg.innerHTML = parts.join("");
    if (meta) meta.textContent = `${recent.length} PTS · PEAK ${Math.round(maxLat)}ms`;
  }

  function renderD1Sparkline(rows) {
    const svg = $("dbg-d1-spark-svg");
    const valEl = $("dbg-d1-spark-val");
    if (!svg || !bridge) return;
    const W = 112;
    const H = 20;
    const padX = 3;
    const padY = 3;
    const recent = rows.slice(-20);
    const parts = [`<line x1="0" y1="${H - 1}" x2="${W}" y2="${H - 1}" class="dbg-spark-base"/>`];

    if (!recent.length) {
      svg.innerHTML = parts.join("");
      if (valEl) valEl.textContent = "—";
      return;
    }

    const lats = recent.map((t) => {
      const v = Number(t?.observation?.elapsed_ms);
      return Number.isFinite(v) && v >= 0 ? v : 0;
    });
    const maxLat = Math.max(120, ...lats);
    const thrY = H - padY - (100 / maxLat) * (H - padY * 2);
    parts.push(`<line x1="0" y1="${thrY.toFixed(1)}" x2="${W}" y2="${thrY.toFixed(1)}" class="dbg-spark-thr"/>`);

    const stepX = recent.length > 1 ? (W - padX * 2) / (recent.length - 1) : 0;
    const pts = [];
    const marks = [];
    for (let i = 0; i < recent.length; i++) {
      const lat = lats[i];
      const x = recent.length > 1 ? padX + i * stepX : W * 0.5;
      const y = H - padY - (lat / maxLat) * (H - padY * 2);
      pts.push(`${x.toFixed(1)},${y.toFixed(1)}`);
      const tip = `#${recent[i].seq} ${recent[i].node || ""} · ${Math.round(lat)}ms`;
      if (lat > 100) {
        marks.push(`<rect x="${(x - 2).toFixed(1)}" y="${(y - 2).toFixed(1)}" width="4" height="4" class="dbg-spark-peak"><title>${bridge.esc(tip)}</title></rect>`);
      } else {
        marks.push(`<rect x="${(x - 1).toFixed(1)}" y="${(y - 1).toFixed(1)}" width="2" height="2" class="dbg-spark-dot"><title>${bridge.esc(tip)}</title></rect>`);
      }
    }
    if (pts.length > 1) {
      parts.push(`<polyline points="${pts.join(" ")}" class="dbg-spark-line"/>`);
    }
    parts.push(...marks);
    svg.innerHTML = parts.join("");

    const latest = Math.round(lats[lats.length - 1]);
    const peaks = lats.filter((v) => v > 100).length;
    if (valEl) valEl.textContent = peaks > 0 ? `${latest}ms · ${peaks}!` : `${latest}ms`;
  }

  function shortFrameId(id) {
    const s = String(id || "");
    return s.length > 8 ? `…${s.slice(-7)}` : s;
  }

  function renderPipelineRibbon(t) {
    const rib = $("dbg-pipeline-ribbon");
    if (!rib || !bridge) return;
    const obs = t.observation || {};
    const res = obs.result || {};
    const dec = t.decision || {};
    const act = t.action;
    const stg = t.stages || {};
    const outcome = dec.outcome || "unknown";
    const hasScore = typeof res.score === "number" && Number.isFinite(res.score);
    const fid = stg.pre_frame_id || t.frame_id || "";
    const obsMs = Number.isFinite(obs.elapsed_ms) ? `${Math.round(obs.elapsed_ms)}ms` : "";
    const capMs = Number.isFinite(stg.capture_ms) ? `${Math.round(stg.capture_ms)}ms` : "";

    const s1 = {
      stage: "抓帧",
      val: capMs || (fid ? shortFrameId(fid) : "—"),
      cls: fid || capMs ? "is-ok" : "is-dim",
    };
    const obsLabel = obs.algorithm && String(obs.algorithm).toLowerCase().includes("ocr") ? "OCR" : "匹配";
    const s2ValParts = [];
    if (hasScore) s2ValParts.push(res.score.toFixed(3));
    else s2ValParts.push(outcome.toUpperCase());
    if (obsMs) s2ValParts.push(obsMs);
    const s2 = {
      stage: obsLabel,
      val: s2ValParts.join(" · "),
      cls: outcome === "error" ? "is-err" : outcome === "matched" ? "is-ok" : "is-warn",
    };
    const s3 = {
      stage: "动作",
      val: act ? `${act.kind} ${act.ok ? "OK" : "FAIL"}` : "NONE",
      cls: !act ? "is-dim" : act.ok ? "is-ice" : "is-err",
    };
    const ver = stg.verification;
    const s4 = {
      stage: "校验",
      val: ver === "verified" ? "PASS" : ver === "failed" ? "FAIL" : ver === "unknown" ? "UNKNOWN" : "—",
      cls: ver === "verified" ? "is-ok" : ver === "failed" ? "is-err" : ver === "unknown" ? "is-warn" : "is-dim",
    };

    rib.innerHTML = [s1, s2, s3, s4]
      .map((s) => `<span class="dbg-rib-node ${s.cls}"><span class="dbg-rib-stage">${bridge.esc(s.stage)}</span><span class="dbg-rib-val">${bridge.esc(s.val)}</span></span>`)
      .join(`<span class="dbg-rib-conn" aria-hidden="true"></span>`);
  }

  function renderTraceInspector() {
    const box = $("dbg-trace-inspector");
    if (!box || !bridge) return;
    const t = bridge.findTraceBySeq(bridge.state.selectedTraceSeq);
    if (!t) {
      box.hidden = true;
      return;
    }
    box.hidden = false;
    const obs = t.observation || {};
    const res = obs.result || {};
    const dec = t.decision || {};
    const act = t.action;
    const stg = t.stages || {};
    const outcome = dec.outcome || "unknown";
    const isErr = outcome === "error" || (act && act.ok === false);

    if ($("dbg-ins-seq")) $("dbg-ins-seq").textContent = `#${t.seq}`;
    const stamp = $("dbg-ins-outcome");
    if (stamp) {
      stamp.textContent = isErr ? "ERROR" : outcome === "matched" ? "MATCHED" : outcome.toUpperCase();
      stamp.className = `dbg-ins-stamp${isErr ? " is-err" : outcome === "matched" ? "" : " is-miss"}`;
    }
    if ($("dbg-ins-node")) $("dbg-ins-node").textContent = t.node || "—";
    if ($("dbg-ins-algo")) {
      const ms = Number.isFinite(obs.elapsed_ms) ? `${Math.round(obs.elapsed_ms)} ms` : "—";
      $("dbg-ins-algo").textContent = `${obs.algorithm || "Observe"} · ${ms}`;
    }
    if ($("dbg-ins-frames")) {
      const f = stg.pre_frame_id && stg.post_frame_id
        ? `${stg.pre_frame_id} → ${stg.post_frame_id}`
        : (t.frame_id || "—");
      $("dbg-ins-frames").textContent = f;
    }

    const metricRow = $("dbg-ins-metric-row");
    const hasScore = typeof res.score === "number" && Number.isFinite(res.score);
    if (metricRow) {
      metricRow.hidden = !hasScore;
      if (hasScore) {
        const ratio = clamp01(res.score);
        const fill = $("dbg-ins-bar-fill");
        const head = $("dbg-ins-bar-head");
        const thr = $("dbg-ins-bar-thr");
        if (fill) {
          fill.className = `dbg-ins-bar-fill${isErr ? " is-err" : outcome === "matched" ? "" : " is-miss"}`;
          fill.style.transform = `scaleX(${ratio.toFixed(3)})`;
        }
        if (head) head.style.left = `${(ratio * 100).toFixed(1)}%`;
        if (thr) {
          if (typeof res.threshold === "number" && Number.isFinite(res.threshold) && res.threshold > 0 && res.threshold < 1) {
            thr.hidden = false;
            thr.style.left = `${(res.threshold * 100).toFixed(1)}%`;
          } else {
            thr.hidden = true;
          }
        }
        if ($("dbg-ins-score")) $("dbg-ins-score").textContent = `${(res.score * 100).toFixed(1)}%`;
        if ($("dbg-ins-action")) {
          const actTxt = act ? `${act.kind}${act.ok ? " · OK" : " · FAIL"}` : "NO ACTION";
          const verTxt = stg.verification ? ` · ${stg.verification}` : "";
          $("dbg-ins-action").textContent = `${actTxt}${verTxt}`;
        }
      }
    }
    renderPipelineRibbon(t);
  }

  function sync() {
    if (!initialized || !bridge) return;
    renderRackInterlock();
    renderLinkCell();

    const st = bridge.state.status?.state || "unknown";
    const runningNow = st === "running" || st === "paused";
    if (runningNow !== state3d.running) {
      state3d.running = runningNow;
      applyDepthTransforms(true);
    }

    const rows = bridge.visibleTraces ? bridge.visibleTraces() : (bridge.state.traces || []);
    let matched = 0;
    let miss = 0;
    let err = 0;
    const lats = [];
    for (const t of rows) {
      const outcome = t?.decision?.outcome;
      if (outcome === "error" || (t?.action && t.action.ok === false)) err += 1;
      else if (outcome === "matched") matched += 1;
      else miss += 1;
      const ms = Number(t?.observation?.elapsed_ms);
      if (Number.isFinite(ms) && ms >= 0) lats.push(ms);
    }

    const total = rows.length;
    if ($("dbg-wb-ratio")) $("dbg-wb-ratio").textContent = `${matched} / ${total}`;
    if ($("dbg-wb-ratio-fill")) {
      const r = total > 0 ? matched / total : 0;
      $("dbg-wb-ratio-fill").style.transform = `scaleX(${clamp01(r).toFixed(3)})`;
    }
    if ($("dbg-wb-ratio-sub")) {
      $("dbg-wb-ratio-sub").textContent = `MATCH ${matched} · MISS ${miss} · ERR ${err}`;
    }

    if (lats.length) {
      const sorted = [...lats].sort((a, b) => a - b);
      const avg = sorted.reduce((acc, v) => acc + v, 0) / sorted.length;
      const p95 = percentile(sorted, 0.95);
      const max = sorted[sorted.length - 1];
      if ($("dbg-wb-lat")) $("dbg-wb-lat").textContent = `${Math.round(avg)} ms`;
      if ($("dbg-wb-lat-sub")) $("dbg-wb-lat-sub").textContent = `P95 ${Math.round(p95)}ms · MAX ${Math.round(max)}ms`;
    } else {
      if ($("dbg-wb-lat")) $("dbg-wb-lat").textContent = "—";
      if ($("dbg-wb-lat-sub")) $("dbg-wb-lat-sub").textContent = "P95 — · MAX —";
    }

    renderScopeSvg(rows);
    renderD1Sparkline(rows);
    renderTraceInspector();

    const rateEl = $("dbg-stream-rate");
    if (rateEl) {
      rateEl.textContent = `BUS · ${bridge.state.events.length} EV · ${bridge.state.logs.length} LOG`;
    }
  }

  function init(desktopBridge) {
    if (initialized) return;
    bridge = desktopBridge;
    initialized = true;
    const svg = $("dbg-wb-scope-svg");
    if (svg) {
      svg.addEventListener("click", (e) => {
        const bar = e.target.closest("[data-scope-seq]");
        if (!bar || !bridge?.selectTraceBySeq) return;
        const seq = Number(bar.getAttribute("data-scope-seq"));
        if (!Number.isFinite(seq)) return;
        bridge.selectTraceBySeq(seq);
        const tr = document.querySelector(`#trace-body tr[data-seq="${seq}"]`);
        tr?.scrollIntoView({ behavior: "smooth", block: "nearest" });
      });
    }
    window.addEventListener("focus", () => {
      state3d.focused = true;
      applyDepthTransforms(true);
    });
    window.addEventListener("blur", () => {
      state3d.focused = false;
      applyDepthTransforms(true);
    });
    document.addEventListener("mouseenter", () => {
      if (document.hasFocus() && !state3d.focused) {
        state3d.focused = true;
        applyDepthTransforms(true);
      }
    });
    window.addEventListener("pointerdown", () => {
      if (!state3d.focused) {
        state3d.focused = true;
        applyDepthTransforms(false);
      }
    }, { passive: true });
    document.addEventListener("visibilitychange", () => {
      state3d.hidden = !!document.hidden;
      applyDepthTransforms(true);
    });
    window.addEventListener("resize", () => applyDepthTransforms(false));
    if (reducedMotionQuery.addEventListener) {
      reducedMotionQuery.addEventListener("change", (ev) => {
        state3d.reducedMotion = !!ev.matches;
        applyDepthTransforms(false);
      });
    }
    sync();
    applyDepthTransforms(false);
  }

  // Read-only DOM fixture helper for CDP verification (never calls RPC)
  function setWorkbenchFixture(data) {
    if (!bridge || !data) return;
    if ("epoch" in data) bridge.state.epoch = data.epoch ?? null;
    if (data.status) bridge.state.status = data.status;
    if (data.authority) bridge.state.authority = data.authority;
    if (data.daemon) bridge.state.daemon = data.daemon;
    if (Array.isArray(data.traces)) {
      bridge.state.traces = data.traces;
      bridge.state.seenTraces = new Set(data.traces.map((t) => t.seq));
    }
    if (Array.isArray(data.events)) {
      bridge.state.events = data.events;
      bridge.state.seenEvents = new Set(data.events.map((e) => `${e.kind}:${e.seq}`));
    }
    if (Array.isArray(data.logs)) {
      bridge.state.logs = data.logs;
      bridge.state.seenLogs = new Set(data.logs.map((l) => l.seq));
    }
    if (data.diag) bridge.state.diag = data.diag;
    if (data.selectedSeq != null) bridge.state.selectedTraceSeq = data.selectedSeq;
    bridge.renderCore?.();
    bridge.renderTraces?.();
    bridge.renderEvents?.();
    bridge.renderLogs?.();
    bridge.renderDiagnosis?.();
    sync();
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
    applyDepthTransforms(false);
  }

  window.MaaDebugUI = {
    init,
    sync,
    applyDepthTransforms,
    getDepthState,
    seedDepthState,
    setDepthPreviewOffset,
    setWorkbenchFixture,
  };
})();
