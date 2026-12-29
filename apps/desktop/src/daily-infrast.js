// maa-desktop — RIIC Infrast Shift preferences, community JSON import, param builder & readonly preview.
// Pure classic IIFE exposing window.MaaDailyInfrast (zero leaked globals).
(function () {
  "use strict";

  const INFRAST_PREFS_KEY = "maa.infrastShiftPrefs";
  const $ = (id) => document.getElementById(id);

  let ctx = {
    getBridge: () => null,
    esc: (v) => String(v ?? ""),
    renderTaskList: () => {},
  };

  let infrastPreviewData = null;
  let infrastPreviewError = "";
  let infrastPreviewPending = false;
  let infrastPrefs = loadInfrastPrefs();

  function esc(v) {
    return ctx.esc(v);
  }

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

  function init(nextCtx) {
    if (nextCtx && typeof nextCtx === "object") {
      ctx = { ...ctx, ...nextCtx };
    }
  }

  function getPrefs() {
    return infrastPrefs;
  }

  function getSchedule() {
    return infrastPrefs?.schedule || null;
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

  function formatInfrastSummary(params) {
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

  async function runInlineInfrastPreview() {
    const bridge = ctx.getBridge();
    if (!bridge || infrastPreviewPending) return;
    infrastPreviewPending = true;
    infrastPreviewError = "";
    ctx.renderTaskList();
    try {
      const res = await bridge.rpc("infrast.preview_shift", buildInfrastShiftParams());
      infrastPreviewData = res;
    } catch (e) {
      infrastPreviewData = null;
      infrastPreviewError = bridge.errText(e);
    } finally {
      infrastPreviewPending = false;
      ctx.renderTaskList();
    }
  }

  function handleClick(e) {
    if (e.target.closest("#daily-infrast-import-btn")) {
      e.preventDefault();
      e.stopPropagation();
      $("daily-infrast-file")?.click();
      return true;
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
      ctx.renderTaskList();
      return true;
    }
    if (e.target.closest("#daily-infrast-preview-btn")) {
      e.preventDefault();
      e.stopPropagation();
      void runInlineInfrastPreview();
      return true;
    }
    return false;
  }

  function handleChange(e) {
    const id = e.target.id;
    if (id === "daily-infrast-file") {
      const file = e.target.files?.[0];
      if (!file) return true;
      const bridge = ctx.getBridge();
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
          ctx.renderTaskList();
        } catch (err) {
          bridge?.toast?.(`排班 JSON 解析失败：${err.message || err}`, "err");
        }
      };
      reader.readAsText(file, "utf-8");
      return true;
    }
    if (id === "daily-infrast-layout") {
      infrastPrefs.layout = e.target.value;
      saveInfrastPrefs();
      return true;
    }
    if (id === "daily-infrast-shift") {
      infrastPrefs.shiftMode = e.target.value;
      saveInfrastPrefs();
      return true;
    }
    if (id === "daily-infrast-use-drones") {
      infrastPrefs.useDrones = !!e.target.checked;
      saveInfrastPrefs();
      ctx.renderTaskList();
      return true;
    }
    if (id === "daily-infrast-drone-kind") {
      infrastPrefs.droneKind = e.target.value;
      saveInfrastPrefs();
      return true;
    }
    if (id === "daily-infrast-drone-order") {
      infrastPrefs.droneOrder = e.target.value;
      saveInfrastPrefs();
      return true;
    }
    if (["daily-infrast-morale", "daily-infrast-dorm-full", "daily-infrast-drone-index", "daily-infrast-drone-max"].includes(id)) {
      return handleInput(e);
    }
    return false;
  }

  function handleInput(e) {
    const id = e.target.id;
    if (id === "daily-infrast-morale") infrastPrefs.moraleThreshold = Number(e.target.value);
    else if (id === "daily-infrast-dorm-full") infrastPrefs.dormFullMorale = Number(e.target.value);
    else if (id === "daily-infrast-drone-index") infrastPrefs.droneIndex = Number(e.target.value);
    else if (id === "daily-infrast-drone-max") infrastPrefs.droneMaxSpend = Number(e.target.value);
    else return false;
    saveInfrastPrefs();
    return true;
  }

  window.MaaDailyInfrast = {
    init,
    loadInfrastPrefs,
    saveInfrastPrefs,
    getPrefs,
    getSchedule,
    buildInfrastShiftParams,
    renderInfrastPreviewSummaryHtml,
    renderInfrastShiftPanel,
    formatInfrastSummary,
    runInlineInfrastPreview,
    handleClick,
    handleChange,
    handleInput,
  };
})();
