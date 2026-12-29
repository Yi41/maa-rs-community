// maa-desktop — PRTS Multi-Profile Switcher & Sequential Rotation Drawer (Phase 3A).
// Pure classic IIFE exposing window.MaaDailyProfiles (zero leaked globals, zero credential fields).
(function () {
  "use strict";

  const $ = (id) => document.getElementById(id);

  let ctx = {
    getBridge: () => null,
    esc: (v) => String(v ?? ""),
    onSync: () => {},
  };

  let initialized = false;
  let profileData = {
    active_profile_id: "default",
    profiles: [],
    rotation_policy: {
      continue_on_error: true,
      disconnect_between_profiles: true,
      post_switch_settle_ms: 500,
      per_profile_timeout_secs: 1800,
      webhook_summary: false,
    },
    rotation_status: { status: "idle", outcomes: [] },
  };
  let discoveredSurfaces = [];
  let pendingPreview = null;
  let lastFetchMs = 0;
  let fetchInFlight = false;
  let editingId = null;

  function esc(v) {
    return ctx.esc(v);
  }

  function bridge() {
    return ctx.getBridge();
  }

  async function withOnceGrant(capability, reason, fn) {
    const b = bridge();
    if (!b?.canWrite?.()) {
      b?.toast?.("请先获取 GUI 控制权", "err");
      return null;
    }
    let grantId = null;
    try {
      const g = await b.rpc("policy.grant", {
        capability,
        subject: "gui",
        scope: "once",
        budget: { count: 1 },
        reason,
      });
      grantId = g?.id || null;
      return await fn();
    } finally {
      if (grantId) {
        try {
          await b.rpc("policy.revoke", { grant_id: grantId });
        } catch (_) {
          // Best-effort cleanup if once grant was already consumed.
        }
      }
    }
  }

  async function refreshList(force) {
    const b = bridge();
    if (!b?.state?.daemon?.connected) return;
    const now = Date.now();
    if (fetchInFlight) return;
    if (!force && now - lastFetchMs < 3500) return;
    fetchInFlight = true;
    try {
      const res = await b.rpc("profile.list", {});
      if (res && typeof res === "object") {
        profileData = res;
        lastFetchMs = Date.now();
        render();
      }
    } catch (_) {
      // Older daemon without profile.* RPC; keep default capsule silently.
    } finally {
      fetchInFlight = false;
    }
  }

  async function refreshDiscoveredSurfaces() {
    const b = bridge();
    if (!b?.state?.daemon?.connected) return;
    const provider = $("pd-provider")?.value || "adb";
    if (provider === "mock") {
      discoveredSurfaces = [];
      renderSurfacePicker();
      return;
    }
    try {
      const res = await b.rpc("core.discover_surfaces", { provider });
      discoveredSurfaces = Array.isArray(res?.surfaces) ? res.surfaces : [];
    } catch (_) {
      discoveredSurfaces = [];
    }
    renderSurfacePicker();
  }

  function renderSurfacePicker() {
    const sel = $("pd-surface-pick");
    if (!sel) return;
    if (!discoveredSurfaces.length) {
      sel.innerHTML = '<option value="">（无已发现目标，可手动填写）</option>';
      return;
    }
    const opts = ['<option value="">选择已发现设备 / 窗口…</option>'];
    for (const s of discoveredSurfaces) {
      const label = s.window_title || s.label || s.address || s.surface_id || "unknown";
      const val = s.window_title || s.address || "";
      opts.push(`<option value="${esc(val)}">${esc(label)}</option>`);
    }
    sel.innerHTML = opts.join("");
  }

  function renderCapsule() {
    const btn = $("daily-profile-btn");
    const label = $("daily-profile-label");
    if (!btn || !label) return;
    const active = profileData.active_profile_id || "default";
    const rotating = profileData.rotation_status?.status === "running";
    const entry = (profileData.profiles || []).find((it) => it.profile?.id === active);
    const disp = entry?.profile?.display_name || active;
    label.textContent = rotating
      ? `ROT // ${profileData.rotation_status.current_index || 0}/${profileData.rotation_status.total_profiles || 0}`
      : `ACC // ${disp}`;
    btn.classList.toggle("is-rotating", rotating);
    btn.title = `当前配置档：${active}（点击打开多账号轮换抽屉）`;
  }

  function renderRotationStrip() {
    const strip = $("pd-rotation-strip");
    if (!strip) return;
    const st = profileData.rotation_status || { status: "idle", outcomes: [] };
    const outcomes = Array.isArray(st.outcomes) ? st.outcomes : [];
    if (st.status === "idle" && !outcomes.length) {
      strip.hidden = true;
      return;
    }
    strip.hidden = false;
    strip.classList.toggle("is-running", st.status === "running");
    const stopBtn = $("pd-btn-rot-stop");
    if (stopBtn) stopBtn.hidden = st.status !== "running";
    const textEl = $("pd-rot-status-text");
    if (textEl) {
      const cur = st.current_profile_id ? ` · 当前 ${st.current_profile_id}` : "";
      textEl.textContent = `ROTATION // ${String(st.status || "idle").toUpperCase()} · ${st.current_index || 0}/${st.total_profiles || outcomes.length}${cur}`;
    }
    const pillsEl = $("pd-rot-outcomes");
    if (pillsEl) {
      pillsEl.innerHTML = outcomes
        .map((o) => {
          const cls = o.status === "completed" ? "is-completed" : o.status === "failed" ? "is-failed" : "is-skipped";
          return `<span class="prts-rot-pill ${cls}" title="${esc(o.reason || o.status)}">${esc(o.profile_id)}:${esc(o.status)}</span>`;
        })
        .join("");
    }
  }

  function renderList() {
    const listEl = $("pd-list");
    if (!listEl) return;
    const items = profileData.profiles || [];
    const b = bridge();
    const canWrite = !!b?.canWrite?.() && !b?.state?.busy;
    const running = b?.state?.status?.state === "running" || profileData.rotation_status?.status === "running";
    if (!items.length) {
      listEl.innerHTML = '<div class="prts-pd-empty">暂无配置档，连接 daemon 后自动加载。</div>';
      return;
    }
    listEl.innerHTML = items
      .map((item) => {
        const p = item.profile || {};
        const isActive = !!item.active;
        const surf = p.surface || {};
        const target = surf.window_title || surf.address || "—";
        const stepsCount = Array.isArray(p.daily_plan?.steps) ? p.daily_plan.steps.length : 0;
        const badges = [];
        if (isActive) badges.push("当前");
        if (!p.enabled) badges.push("已禁用");
        const canDel = canWrite && !running && !isActive && p.id !== "default";
        const canSwitch = canWrite && !running && !isActive;
        return `<div class="prts-pd-card${isActive ? " is-active" : ""}" data-profile-id="${esc(p.id)}">
          <div class="prts-pd-card-top">
            <span class="prts-pd-card-name">${esc(p.display_name || p.id)}${badges.length ? ` <span class="prts-kicker">[${esc(badges.join("·"))}]</span>` : ""}</span>
            <span class="prts-pd-card-meta">#${esc(p.order ?? 0)} · ${esc(surf.provider || "adb")}</span>
          </div>
          <div class="prts-pd-card-meta">ID=${esc(p.id)} · TARGET=${esc(target)} · STEPS=${stepsCount}</div>
          <div class="prts-pd-card-actions">
            <button type="button" data-pd-action="switch" data-id="${esc(p.id)}" ${canSwitch ? "" : "disabled"}>切换</button>
            <button type="button" data-pd-action="edit" data-id="${esc(p.id)}">编辑</button>
            <button type="button" data-pd-action="delete" data-id="${esc(p.id)}" ${canDel ? "" : "disabled"}>删除</button>
          </div>
        </div>`;
      })
      .join("");
  }

  function render() {
    renderCapsule();
    renderRotationStrip();
    renderList();
    const previewBtn = $("pd-btn-rot-preview");
    if (previewBtn) {
      previewBtn.disabled = !bridge()?.state?.daemon?.connected;
    }
    const saveBtn = $("pd-btn-save");
    if (saveBtn) {
      saveBtn.disabled = !bridge()?.canWrite?.() || !!bridge()?.state?.busy;
    }
  }

  function fillForm(profile) {
    editingId = profile?.id || null;
    if ($("pd-id")) $("pd-id").value = profile?.id || "";
    if ($("pd-name")) $("pd-name").value = profile?.display_name || "";
    if ($("pd-order")) $("pd-order").value = String(profile?.order ?? 1);
    if ($("pd-provider")) $("pd-provider").value = profile?.surface?.provider || "adb";
    if ($("pd-address")) {
      $("pd-address").value = profile?.surface?.window_title || profile?.surface?.address || "";
    }
    if ($("pd-enabled")) $("pd-enabled").checked = profile ? profile.enabled !== false : true;
    if ($("pd-plan")) {
      const steps = profile?.daily_plan?.steps;
      $("pd-plan").value = Array.isArray(steps) ? JSON.stringify(steps) : '[{"type":"SanityInspect","params":{}}]';
    }
    void refreshDiscoveredSurfaces();
  }

  function toggleDrawer(forceOpen) {
    const drawer = $("daily-profiles-drawer");
    if (!drawer) return;
    const open = typeof forceOpen === "boolean" ? forceOpen : drawer.hidden;
    drawer.hidden = !open;
    if (open) {
      void refreshList(true);
      void refreshDiscoveredSurfaces();
    }
  }

  async function handleSave() {
    const b = bridge();
    const id = String($("pd-id")?.value || "").trim();
    const name = String($("pd-name")?.value || "").trim() || id;
    const order = Number.parseInt($("pd-order")?.value || "1", 10) || 1;
    const provider = String($("pd-provider")?.value || "adb").trim();
    const target = String($("pd-address")?.value || "").trim();
    const enabled = !!$("pd-enabled")?.checked;
    let steps = [];
    const rawSteps = String($("pd-plan")?.value || "").trim();
    if (rawSteps) {
      try {
        const parsed = JSON.parse(rawSteps);
        if (!Array.isArray(parsed)) throw new Error("步骤须为 JSON 数组");
        steps = parsed;
      } catch (e) {
        b?.toast?.(`daily_plan 步骤 JSON 无效：${e.message || e}`, "err");
        return;
      }
    }
    const surface = { provider };
    if (target) {
      if (provider === "pc_window") surface.window_title = target;
      else surface.address = target;
    }
    const profile = {
      id,
      display_name: name,
      order,
      enabled,
      surface,
      switch_strategy: "multi_surface",
      daily_plan: { steps },
    };
    try {
      await withOnceGrant("config:write", `save profile ${id}`, () =>
        b.rpc("profile.upsert", { profile }),
      );
      b?.toast?.(`已保存配置档：${name}`, "ok");
      editingId = null;
      await refreshList(true);
    } catch (e) {
      b?.toast?.(`保存失败：${e.message || e}`, "err");
    }
  }

  async function handleSwitch(id) {
    const b = bridge();
    if (!b?.canWrite?.()) {
      b?.toast?.("请先获取 GUI 控制权", "err");
      return;
    }
    try {
      await b.rpc("profile.switch", { profile_id: id, disconnect: true, auto_connect: false });
      b?.toast?.(`已切换至配置档：${id}`, "ok");
      await refreshList(true);
      ctx.onSync();
    } catch (e) {
      b?.toast?.(`切换失败：${e.message || e}`, "err");
    }
  }

  async function handleDelete(id) {
    const b = bridge();
    try {
      await withOnceGrant("config:write", `delete profile ${id}`, () =>
        b.rpc("profile.delete", { profile_id: id }),
      );
      b?.toast?.(`已删除配置档：${id}`, "ok");
      await refreshList(true);
    } catch (e) {
      b?.toast?.(`删除失败：${e.message || e}`, "err");
    }
  }

  async function openRotationPreview() {
    const b = bridge();
    if (!b?.state?.daemon?.connected) return;
    try {
      const preview = await b.rpc("profile.rotation.preview", {});
      pendingPreview = preview;
      const digestEl = $("rd-digest");
      if (digestEl) digestEl.textContent = preview.rotation_plan_digest || "—";
      const listEl = $("rd-targets");
      if (listEl) {
        const targets = Array.isArray(preview.targets) ? preview.targets : [];
        if (!targets.length) {
          listEl.innerHTML = '<div class="prts-pd-empty">当前没有已启用的配置档。</div>';
        } else {
          listEl.innerHTML = targets
            .map((t) => {
              const reachCls = t.reachable ? "prts-rd-badge-ok" : "prts-rd-badge-warn";
              const reachTxt = t.reachable ? "就绪" : "未发现";
              const steps = (t.steps || []).map((s) => s.type).join(" → ") || "无步骤";
              const caps = (t.required_capabilities || []).join(", ") || "只读";
              return `<div class="prts-rd-target${t.reachable ? "" : " is-offline"}">
                <div class="prts-pd-card-top">
                  <span class="prts-pd-card-name">${esc(t.display_name || t.profile_id)} <span class="prts-kicker">(${esc(t.profile_id)})</span></span>
                  <span class="${reachCls}">${esc(t.provider)} · ${reachTxt}</span>
                </div>
                <div class="prts-pd-card-meta">STEPS: ${esc(steps)}</div>
                <div class="prts-pd-card-meta">CAPS: ${esc(caps)}${t.needs_approval ? " · 需额外授写权限" : ""}</div>
              </div>`;
            })
            .join("");
        }
      }
      const confirmBtn = $("rd-btn-confirm");
      if (confirmBtn) {
        confirmBtn.disabled = !b.canWrite() || !(preview.targets || []).length;
      }
      const dlg = $("rotation-preflight-dialog");
      if (dlg && typeof dlg.showModal === "function") {
        dlg.showModal();
        // Default focus stays on Cancel for safety.
        $("rd-btn-cancel")?.focus();
      }
    } catch (e) {
      b?.toast?.(`轮换预检失败：${e.message || e}`, "err");
    }
  }

  async function confirmRotationStart() {
    const b = bridge();
    const dlg = $("rotation-preflight-dialog");
    const continueOnError = !!$("rd-continue-on-error")?.checked;
    try {
      const res = await b.rpc("profile.rotation.start", {
        rotation_policy: { continue_on_error: continueOnError },
      });
      if (dlg?.open) dlg.close();
      b?.toast?.(`已启动多号轮换：${res?.rotation_id || ""}`, "ok");
      await refreshList(true);
    } catch (e) {
      b?.toast?.(`启动轮换失败：${e.message || e}`, "err");
    }
  }

  async function stopRotation() {
    const b = bridge();
    try {
      await b.rpc("profile.rotation.stop", {});
      b?.toast?.("已请求中止轮换", "ok");
      await refreshList(true);
    } catch (e) {
      b?.toast?.(`中止失败：${e.message || e}`, "err");
    }
  }

  function bindEvents() {
    $("daily-profile-btn")?.addEventListener("click", () => toggleDrawer());
    $("pd-btn-close")?.addEventListener("click", () => toggleDrawer(false));
    $("pd-btn-refresh")?.addEventListener("click", () => {
      void refreshList(true);
      void refreshDiscoveredSurfaces();
    });
    $("pd-provider")?.addEventListener("change", () => void refreshDiscoveredSurfaces());
    $("pd-surface-pick")?.addEventListener("change", (ev) => {
      if (ev.target.value && $("pd-address")) $("pd-address").value = ev.target.value;
    });
    $("pd-btn-new")?.addEventListener("click", () => fillForm(null));
    $("pd-btn-save")?.addEventListener("click", () => void handleSave());
    $("pd-btn-rot-preview")?.addEventListener("click", () => void openRotationPreview());
    $("pd-btn-rot-stop")?.addEventListener("click", () => void stopRotation());
    $("rd-btn-cancel")?.addEventListener("click", () => $("rotation-preflight-dialog")?.close());
    $("rd-btn-confirm")?.addEventListener("click", () => void confirmRotationStart());
    $("pd-list")?.addEventListener("click", (ev) => {
      const btn = ev.target.closest("button[data-pd-action]");
      if (!btn) return;
      const action = btn.dataset.pdAction;
      const id = btn.dataset.id;
      if (!id) return;
      if (action === "edit") {
        const entry = (profileData.profiles || []).find((it) => it.profile?.id === id);
        if (entry?.profile) fillForm(entry.profile);
      } else if (action === "switch") {
        void handleSwitch(id);
      } else if (action === "delete") {
        void handleDelete(id);
      }
    });
  }

  function init(nextCtx) {
    if (initialized) return;
    ctx = { ...ctx, ...nextCtx };
    initialized = true;
    bindEvents();
    render();
    void refreshList(true);
  }

  function sync() {
    if (!initialized) return;
    render();
    void refreshList(false);
  }

  window.MaaDailyProfiles = {
    init,
    sync,
    refresh: () => refreshList(true),
    toggleDrawer,
    getEditingId: () => editingId,
    getPendingPreview: () => pendingPreview,
  };
})();
