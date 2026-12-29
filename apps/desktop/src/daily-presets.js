// maa-desktop Phase 2 — Stage quick-picks, fight prefs & custom daily presets.
// Zero-build classic IIFE exposing window.MaaDailyPresets.
(function () {
  "use strict";

  const STAGE_QUICK_PICKS = Object.freeze(["1-7", "CE-6", "LS-6", "AP-5", "CA-5"]);
  const MAX_CUSTOM_PRESETS = 6;
  const MAX_PRESET_NAME_LEN = 16;

  const FIGHT_PREFS_KEY = "maa.dailyFightPrefs";
  const CUSTOM_PRESETS_KEY = "maa.dailyCustomPresets";

  const DEFAULT_FIGHT_PREFS = Object.freeze({
    stageCode: "1-7",
    maxRuns: 1,
    minSanity: 0,
    requireAuto: true,
  });

  function sanitizeName(raw) {
    const trimmed = String(raw ?? "").trim();
    if (!trimmed) return "";
    return Array.from(trimmed).slice(0, MAX_PRESET_NAME_LEN).join("");
  }

  function sanitizeFightPrefs(raw) {
    const src = raw && typeof raw === "object" ? raw : {};
    const stageRaw = String(src.stageCode ?? DEFAULT_FIGHT_PREFS.stageCode).trim().toUpperCase();
    const stageCode = stageRaw && stageRaw.length <= 16 ? stageRaw : DEFAULT_FIGHT_PREFS.stageCode;
    const runsNum = Number(src.maxRuns);
    const maxRuns = Number.isInteger(runsNum) && runsNum >= 1 && runsNum <= 999
      ? runsNum
      : DEFAULT_FIGHT_PREFS.maxRuns;
    const minNum = Number(src.minSanity);
    const minSanity = Number.isInteger(minNum) && minNum >= 0 && minNum <= 999
      ? minNum
      : DEFAULT_FIGHT_PREFS.minSanity;
    const requireAuto = typeof src.requireAuto === "boolean"
      ? src.requireAuto
      : DEFAULT_FIGHT_PREFS.requireAuto;
    return { stageCode, maxRuns, minSanity, requireAuto };
  }

  function loadFightPrefs() {
    try {
      const raw = localStorage.getItem(FIGHT_PREFS_KEY);
      if (!raw) return { ...DEFAULT_FIGHT_PREFS };
      return sanitizeFightPrefs(JSON.parse(raw));
    } catch (_) {
      return { ...DEFAULT_FIGHT_PREFS };
    }
  }

  function saveFightPrefs(prefs) {
    const clean = sanitizeFightPrefs(prefs);
    try {
      localStorage.setItem(FIGHT_PREFS_KEY, JSON.stringify(clean));
    } catch (_) {
      // ignore storage failure
    }
    return clean;
  }

  function sanitizePresetEntry(raw) {
    if (!raw || typeof raw !== "object") return null;
    const id = String(raw.id ?? "").trim();
    const name = sanitizeName(raw.name);
    const tasks = Array.isArray(raw.tasks)
      ? [...new Set(raw.tasks.filter((t) => typeof t === "string" && t.length > 0))]
      : [];
    if (!id || !name || !tasks.length) return null;
    return {
      id,
      name,
      tasks,
      fightPrefs: raw.fightPrefs ? sanitizeFightPrefs(raw.fightPrefs) : null,
    };
  }

  function persistPresets(list) {
    const capped = list.slice(0, MAX_CUSTOM_PRESETS);
    try {
      localStorage.setItem(CUSTOM_PRESETS_KEY, JSON.stringify(capped));
    } catch (_) {
      // ignore storage failure
    }
    return capped;
  }

  function loadCustomPresets() {
    try {
      const raw = localStorage.getItem(CUSTOM_PRESETS_KEY);
      if (!raw) return [];
      const parsed = JSON.parse(raw);
      if (!Array.isArray(parsed)) return [];
      const out = [];
      for (const item of parsed) {
        const entry = sanitizePresetEntry(item);
        if (entry) out.push(entry);
        if (out.length >= MAX_CUSTOM_PRESETS) break;
      }
      return out;
    } catch (_) {
      return [];
    }
  }

  function makePresetId() {
    return `cp-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`;
  }

  function saveCustomPreset(preset) {
    const list = loadCustomPresets();
    const src = preset && typeof preset === "object" ? preset : {};
    const name = sanitizeName(src.name);
    const tasks = Array.isArray(src.tasks)
      ? [...new Set(src.tasks.filter((t) => typeof t === "string" && t.length > 0))]
      : [];
    if (!name || !tasks.length) {
      return { ok: false, reason: "invalid", preset: null, presets: list };
    }
    const id = src.id ? String(src.id).trim() : makePresetId();
    const entry = {
      id,
      name,
      tasks,
      fightPrefs: src.fightPrefs ? sanitizeFightPrefs(src.fightPrefs) : null,
    };
    const existingIdx = list.findIndex((p) => p.id === id);
    if (existingIdx >= 0) {
      list[existingIdx] = entry;
      return { ok: true, preset: entry, presets: persistPresets(list) };
    }
    if (list.length >= MAX_CUSTOM_PRESETS) {
      return { ok: false, reason: "limit", preset: null, presets: list };
    }
    list.push(entry);
    return { ok: true, preset: entry, presets: persistPresets(list) };
  }

  function deleteCustomPreset(id) {
    const targetId = String(id ?? "").trim();
    const next = loadCustomPresets().filter((p) => p.id !== targetId);
    return persistPresets(next);
  }

  window.MaaDailyPresets = {
    STAGE_QUICK_PICKS,
    MAX_CUSTOM_PRESETS,
    MAX_PRESET_NAME_LEN,
    loadFightPrefs,
    saveFightPrefs,
    loadCustomPresets,
    saveCustomPreset,
    deleteCustomPreset,
  };
})();
