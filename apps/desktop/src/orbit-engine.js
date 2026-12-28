// maa-rs desktop procedural Rhine orbit & barcode SVG engine (zero build, pure classic JS).
(function () {
  "use strict";

  const $ = (id) => document.getElementById(id);

  function clamp01(v) {
    return Math.max(0, Math.min(1, Number(v) || 0));
  }

  let currentSplashOrbit = null;
  let bgOrbitEpochMs = performance.now();
  let orbitRefitRaf = 0;
  let splashNonce = 0;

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
  // - 3-tier strokeBoost calibration: splash 1.0 / daily 1.18 / debug 1.0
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

  function mountSeed(seedOverride) {
    const timeSeed = seedOverride
      ? { fullSeed: String(seedOverride), label: String(seedOverride).slice(-6) }
      : formatTimeSeed(new Date(), splashNonce++);
    const orbit = buildSplashOrbitSvg(timeSeed.fullSeed, getStageAspect());
    const motion = buildSplashMotionProfile(timeSeed.fullSeed, orbit.harmonicK);
    currentSplashOrbit = orbit;
    syncBackgroundOrbits(orbit);
    return { timeSeed, orbit, motion };
  }

  function initSeedIfEmpty() {
    if (!currentSplashOrbit) {
      const ts = formatTimeSeed(new Date(), splashNonce++);
      currentSplashOrbit = buildSplashOrbitSvg(ts.fullSeed, getStageAspect());
      syncBackgroundOrbits(currentSplashOrbit);
    }
    return currentSplashOrbit;
  }

  function getCurrentOrbit() {
    return currentSplashOrbit;
  }

  window.MaaOrbitEngine = {
    initSeedIfEmpty,
    mountSeed,
    getCurrentOrbit,
    syncBackgroundOrbits,
    refitOrbitCurvesOnResize,
    resetBgOrbitZero,
    syncBgOrbitPhase,
    getCurrentOrbitMeta,
    buildSplashMotionProfile,
    buildSplashBarcodeSvg,
    formatTimeSeed,
    makeSeededRng,
    getStageAspect,
    buildSplashOrbitSvg,
  };
})();
