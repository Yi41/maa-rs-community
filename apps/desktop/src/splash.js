// maa-rs desktop PRTS access handshake splash lifecycle (zero build, pure classic JS).
(function () {
  "use strict";

  const $ = (id) => document.getElementById(id);

  function clamp01(v) {
    return Math.max(0, Math.min(1, Number(v) || 0));
  }

  const SPLASH_GLYPHS = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789#%&*+/<>=";
  const SPLASH_BEATS = [
    { atProg: 0.00, step: 0, prog: 0.14, tile: -1, phase: "HANDSHAKE", decode: "ESTABLISHING LOCAL SESSION", log: "01 // SESSION HANDSHAKE" },
    { atProg: 0.22, step: 1, prog: 0.34, tile: 0, phase: "IPC ATTACH", decode: "BINDING DAEMON DISCOVERY", log: "02 // ATTACHING TO MAAD BUS…" },
    { atProg: 0.48, step: 2, prog: 0.58, tile: 1, phase: "GRAPH SYNC", decode: "LOADING PIPELINE MANIFEST", log: "03 // INDEXING NODES & TEMPLATES…" },
    { atProg: 0.74, step: 3, prog: 0.80, tile: 2, phase: "OPTICS INIT", decode: "CALIBRATING TARGET-LOCK HUD", log: "04 // PREPARING OCR & CAPTURE PLANE…" },
    { atProg: 0.985, step: 4, prog: 1.00, tile: 3, phase: "READY", decode: "READ-ONLY INTERLOCK ENGAGED", log: "05 // TERMINAL ARMED · SAFE MODE" },
  ];

  const splashTimers = [];
  let splashActive = false;
  let splashClockTimer = null;
  let splashDecodeRaf = 0;
  let splashProgRaf = 0;

  let config = {
    getBridge: () => null,
    getReducedMotion: () => false,
  };

  function configure(opts) {
    if (opts && typeof opts === "object") {
      config = { ...config, ...opts };
    }
  }

  function isActive() {
    return splashActive;
  }

  function isReducedMotion() {
    return !!config.getReducedMotion?.();
  }

  function setSplashProgress(prog) {
    const p = clamp01(prog);
    const fill = $("prts-splash-prog-fill");
    const rail = $("prts-splash-prog-head-rail");
    if (fill) fill.style.transform = `scaleX(${p.toFixed(4)})`;
    if (rail) rail.style.transform = `translateX(${((p - 1) * 100).toFixed(3)}%)`;
  }

  function applySplashRhythm(prog) {
    const p = clamp01(prog);
    setSplashProgress(p);
    const orb = window.MaaOrbitEngine?.getCurrentOrbit?.();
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
    const bridge = config.getBridge?.();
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
    if (isReducedMotion()) {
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
    if (isReducedMotion()) {
      root.classList.add("is-exiting");
      splashTimers.push(setTimeout(() => {
        root.hidden = true;
        root.classList.remove("is-seam-flash", "is-exiting");
      }, 220));
      return;
    }
    root.classList.add("is-seam-flash");
    window.MaaOrbitEngine?.resetBgOrbitZero?.();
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
    const { timeSeed, orbit, motion } = window.MaaOrbitEngine.mountSeed(seedOverride);
    const orbitSvg = $("prts-splash-orbits");
    if (orbitSvg) orbitSvg.innerHTML = orbit.svgInner;
    if ($("prts-splash-seed")) $("prts-splash-seed").textContent = `${orbit.family} · ${motion.mode} // T-${timeSeed.label}`;
    if ($("prts-splash-formula")) $("prts-splash-formula").textContent = orbit.formula;
    const bc = $("prts-splash-barcode");
    if (bc) bc.innerHTML = window.MaaOrbitEngine.buildSplashBarcodeSvg(`PRTS-${timeSeed.fullSeed}`, 148, 24);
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
    root.classList.toggle("is-reduced", isReducedMotion());
    root.hidden = false;

    const { motion } = mountSplashSeed(seedOverride);
    updateSplashTelemetry();
    setSplashClock();
    splashClockTimer = setInterval(setSplashClock, 1000);

    if (isReducedMotion()) {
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
    root.classList.toggle("is-reduced", isReducedMotion());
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

  window.MaaSplash = {
    configure,
    isActive,
    SPLASH_BEATS,
    SPLASH_GLYPHS,
    applySplashRhythm,
    setSplashProgress,
    applySplashStepVisuals,
    updateSplashTelemetry,
    setSplashClock,
    decodeSplashText,
    clearSplashTimers,
    finishSplash,
    skipSplash,
    mountSplashSeed,
    playSplash,
    previewSplashFixture,
  };
})();
