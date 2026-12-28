// maa-rs desktop optical target-lock HUD & Rhine specimen lightbox renderer (zero build, pure classic JS).
(function () {
  "use strict";

  const $ = (id) => document.getElementById(id);

  const KIND_STAMP = {
    lock: "LOCK",
    ocr: "OCR",
    miss: "MISS",
    roi: "ROI",
    tap: "TAP",
  };

  const DET_PRIORITY = { lock: 0, miss: 1, ocr: 2, tap: 3, roi: 4 };

  let activeLightboxIdx = null;
  let activeMonitorIdx = null;
  let localVisionHudEnabled = true;

  let config = {
    getBridge: () => null,
    getPreviewData: () => null,
    getLightboxData: () => null,
    isVisionHudEnabled: () => localVisionHudEnabled,
    setVisionHudEnabled: (on) => { localVisionHudEnabled = !!on; },
    saveVisionPref: () => {},
    getActiveMonitorDet: () => activeMonitorIdx,
    setActiveMonitorDet: null,
  };

  function configure(opts) {
    if (opts && typeof opts === "object") {
      config = { ...config, ...opts };
    }
  }

  function isHudEnabled() {
    return !!config.isVisionHudEnabled?.();
  }

  function getActiveLightboxIdx() {
    return activeLightboxIdx;
  }

  function setActiveLightboxIdx(idx) {
    activeLightboxIdx = idx == null ? null : Number(idx);
  }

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
    const bridge = config.getBridge?.();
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

  function setActiveMonitorDet(idx) {
    activeMonitorIdx = idx == null ? null : String(idx);
    if (typeof config.setActiveMonitorDet === "function") {
      config.setActiveMonitorDet(activeMonitorIdx);
    }
    const active = activeMonitorIdx;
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
    const previewData = config.getPreviewData?.();
    const dets = previewData?.detections || [];
    if (!isHudEnabled() || !dets.length) {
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
    const lightboxData = config.getLightboxData?.();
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
    const lightboxData = config.getLightboxData?.();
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
        isHudEnabled(),
        { detailed: true, activeIdx: active },
      );
    }
  }

  function renderLightboxDossier() {
    const lightboxData = config.getLightboxData?.();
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
    if (!isHudEnabled() || !dets.length) {
      dossier.hidden = true;
      if (body) body.classList.add("is-solo");
      listEl.innerHTML = "";
      return;
    }
    dossier.hidden = false;
    if (body) body.classList.remove("is-solo");
    if (countEl) countEl.textContent = String(dets.length);
    if (bc && !bc.innerHTML) bc.innerHTML = window.MaaOrbitEngine.buildSplashBarcodeSvg("RHODES-SPECIMEN-OPTICS", 280, 16);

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
    const previewData = config.getPreviewData?.();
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
      isHudEnabled(),
      { detailed: false },
    );
    renderMonitorVisionStrip();
  }

  function refreshLightboxOverlay() {
    const dlg = $("frame-lightbox");
    const lightboxData = config.getLightboxData?.();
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
      isHudEnabled(),
      { detailed: true, activeIdx: activeLightboxIdx },
    );
    renderLightboxDossier();
  }

  function setVisionHudEnabled(on) {
    const next = !!on;
    config.setVisionHudEnabled?.(next);
    config.saveVisionPref?.(next);
    if ($("daily-toggle-vision-hud")) $("daily-toggle-vision-hud").checked = next;
    if ($("lightbox-toggle-vision-hud")) $("lightbox-toggle-vision-hud").checked = next;
    refreshPreviewOverlay();
    refreshLightboxOverlay();
  }

  function findLatestTraceWithVision() {
    const bridge = config.getBridge?.();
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

  window.MaaVisionHud = {
    configure,
    KIND_STAMP,
    clamp01,
    cleanDetName,
    formatDetCoords,
    sameRect,
    validRect,
    extractVisionDetectionsForFrame,
    svgElNode,
    buildPinMap,
    renderVisionOverlay,
    placeVisionPin,
    setActiveMonitorDet,
    renderMonitorVisionStrip,
    defaultLightboxDetIndex,
    updateLightboxHero,
    setActiveLightboxDet,
    setActiveLightboxIdx,
    getActiveLightboxIdx,
    renderLightboxDossier,
    refreshPreviewOverlay,
    refreshLightboxOverlay,
    setVisionHudEnabled,
    findLatestTraceWithVision,
  };
})();
