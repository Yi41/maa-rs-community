//! Persistent profile registry (`<state_dir>/profiles.json` & `<profile_dir>/profile.json`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use maa_types::error::{MaaCode, MaaError};
use maa_types::profile::{
    reject_forbidden_credential_keys, validate_profile_id, ProfileConfig, ProfilesRegistry,
    RotationPolicy, SurfaceSwitchStrategy, DEFAULT_PROFILE_ID, PROFILE_SCHEMA_VERSION,
};
use serde_json::{json, Value};

const MAX_REGISTRY_FILE: u64 = 256 * 1024;
const ALLOWED_PROVIDERS: &[&str] = &["adb", "pc_window", "mock"];

/// Returns the isolated state directory for `profile_id`.
/// The implicit `"default"` profile reuses `root_state_dir` directly for zero-migration
/// backward compatibility; named profiles live under `<root_state_dir>/profiles/<profile_id>`.
pub fn resolve_profile_state_dir(root_state_dir: &Path, profile_id: &str) -> PathBuf {
    if profile_id == DEFAULT_PROFILE_ID {
        root_state_dir.to_path_buf()
    } else {
        root_state_dir.join("profiles").join(profile_id)
    }
}

fn invalid_profile(code: &str, msg: impl Into<String>) -> MaaError {
    MaaError::new(MaaCode::InvalidParams, msg).context(json!({ "reason_code": code }))
}

fn sort_profiles(profiles: &mut [ProfileConfig]) {
    profiles.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.id.cmp(&b.id)));
}

fn validate_profile(cfg: &ProfileConfig) -> Result<(), MaaError> {
    validate_profile_id(&cfg.id).map_err(|e| invalid_profile("invalid_profile_id", e))?;
    if cfg.display_name.trim().is_empty() || cfg.display_name.chars().count() > 64 {
        return Err(invalid_profile(
            "invalid_profile_name",
            "display_name must be 1..=64 characters",
        ));
    }
    if cfg.switch_strategy != SurfaceSwitchStrategy::MultiSurface {
        return Err(invalid_profile(
            "unsupported_feature",
            "only `multi_surface` switch_strategy is implemented in Phase 3A; in-game cached list and manual handoff are deferred until after Phase 3B/3C",
        ));
    }
    let provider = cfg.surface.provider.trim().to_ascii_lowercase();
    if !ALLOWED_PROVIDERS.contains(&provider.as_str()) {
        return Err(invalid_profile(
            "invalid_surface_provider",
            format!("unsupported surface provider `{}`", cfg.surface.provider),
        ));
    }
    if let Some(plan) = cfg.daily_plan.as_ref() {
        validate_daily_plan_shape(plan)?;
    }
    Ok(())
}

pub(super) fn validate_daily_plan_shape(plan: &Value) -> Result<(), MaaError> {
    let Some(obj) = plan.as_object() else {
        return Err(invalid_profile(
            "invalid_daily_plan",
            "daily_plan must be a JSON object with a `steps` array",
        ));
    };
    let Some(steps) = obj.get("steps") else {
        return Ok(());
    };
    let Some(arr) = steps.as_array() else {
        return Err(invalid_profile(
            "invalid_daily_plan",
            "daily_plan.steps must be an array",
        ));
    };
    if arr.len() > 32 {
        return Err(invalid_profile(
            "invalid_daily_plan",
            "daily_plan.steps cannot exceed 32 items",
        ));
    }
    for (idx, step) in arr.iter().enumerate() {
        let Some(s) = step.as_object() else {
            return Err(invalid_profile(
                "invalid_daily_plan",
                format!("daily_plan.steps[{idx}] must be an object"),
            ));
        };
        let task_type = s
            .get("type")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                invalid_profile(
                    "invalid_daily_plan",
                    format!("daily_plan.steps[{idx}] missing non-empty `type`"),
                )
            })?;
        if maa_types::task::task_policy_metadata(task_type).is_none() {
            return Err(invalid_profile(
                "unsupported_capability",
                format!("daily_plan.steps[{idx}] references unsupported task `{task_type}`"),
            ));
        }
        if let Some(params) = s.get("params") {
            if !params.is_object() {
                return Err(invalid_profile(
                    "invalid_daily_plan",
                    format!("daily_plan.steps[{idx}].params must be an object"),
                ));
            }
        }
    }
    Ok(())
}

fn ensure_default_profile(reg: &mut ProfilesRegistry) {
    if !reg.profiles.iter().any(|p| p.id == DEFAULT_PROFILE_ID) {
        reg.profiles.push(ProfileConfig::default());
    }
    sort_profiles(&mut reg.profiles);
    if !reg.profiles.iter().any(|p| p.id == reg.active_profile_id) {
        reg.active_profile_id = DEFAULT_PROFILE_ID.to_string();
    }
    reg.schema_version = PROFILE_SCHEMA_VERSION;
}

fn atomic_write_json(path: &Path, value: &Value, seq: u64) -> Result<(), MaaError> {
    let text = serde_json::to_string_pretty(value)?;
    if text.len() as u64 > MAX_REGISTRY_FILE {
        return Err(invalid_profile(
            "profile_file_too_large",
            "profile configuration exceeds 256 KiB",
        ));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("profiles.json");
    let tmp = path.with_file_name(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    if let Err(e) = std::fs::write(&tmp, text) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

pub struct ProfileStore {
    root_state_dir: PathBuf,
    registry_path: PathBuf,
    inner: Mutex<ProfilesRegistry>,
    tmp_seq: AtomicU64,
}

impl ProfileStore {
    pub fn load(root_state_dir: &Path) -> Self {
        let registry_path = root_state_dir.join("profiles.json");
        let mut reg = if registry_path.exists() {
            std::fs::metadata(&registry_path)
                .ok()
                .filter(|m| m.len() <= MAX_REGISTRY_FILE)
                .and_then(|_| std::fs::read_to_string(&registry_path).ok())
                .and_then(|text| serde_json::from_str::<ProfilesRegistry>(&text).ok())
                .unwrap_or_default()
        } else {
            ProfilesRegistry::default()
        };
        // Reject any persisted profile id that fails strict validation.
        reg.profiles.retain(|p| validate_profile_id(&p.id).is_ok());
        ensure_default_profile(&mut reg);
        Self {
            root_state_dir: root_state_dir.to_path_buf(),
            registry_path,
            inner: Mutex::new(reg),
            tmp_seq: AtomicU64::new(0),
        }
    }

    pub fn root_state_dir(&self) -> &Path {
        &self.root_state_dir
    }

    pub fn active_profile_id(&self) -> String {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_profile_id
            .clone()
    }

    pub fn active_state_dir(&self) -> PathBuf {
        let id = self.active_profile_id();
        resolve_profile_state_dir(&self.root_state_dir, &id)
    }

    pub fn snapshot(&self) -> ProfilesRegistry {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn list(&self) -> Vec<ProfileConfig> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .profiles
            .clone()
    }

    pub fn get(&self, id: &str) -> Option<ProfileConfig> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .profiles
            .iter()
            .find(|p| p.id == id)
            .cloned()
    }

    pub fn rotation_policy(&self) -> RotationPolicy {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rotation
            .clone()
    }

    pub fn upsert_from_value(&self, raw: &Value) -> Result<ProfileConfig, MaaError> {
        reject_forbidden_credential_keys(raw)
            .map_err(|e| invalid_profile("forbidden_credential_field", e))?;
        let mut cfg: ProfileConfig = serde_json::from_value(raw.clone()).map_err(|e| {
            invalid_profile("invalid_profile", format!("invalid profile JSON: {e}"))
        })?;
        cfg.schema_version = PROFILE_SCHEMA_VERSION;
        cfg.surface.provider = cfg.surface.provider.trim().to_ascii_lowercase();
        validate_profile(&cfg)?;

        let mut reg = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = reg.profiles.iter_mut().find(|p| p.id == cfg.id) {
            *existing = cfg.clone();
        } else {
            if reg.profiles.len() >= 32 {
                return Err(invalid_profile(
                    "profile_limit_reached",
                    "at most 32 profiles are supported",
                ));
            }
            reg.profiles.push(cfg.clone());
        }
        sort_profiles(&mut reg.profiles);
        let reg_val = serde_json::to_value(&*reg)?;
        let prof_val = serde_json::to_value(&cfg)?;
        let seq1 = self.tmp_seq.fetch_add(1, Ordering::Relaxed);
        let seq2 = self.tmp_seq.fetch_add(1, Ordering::Relaxed);
        let prof_path =
            resolve_profile_state_dir(&self.root_state_dir, &cfg.id).join("profile.json");
        atomic_write_json(&prof_path, &prof_val, seq1)?;
        atomic_write_json(&self.registry_path, &reg_val, seq2)?;
        Ok(cfg)
    }

    pub fn delete(&self, id: &str) -> Result<ProfileConfig, MaaError> {
        validate_profile_id(id).map_err(|e| invalid_profile("invalid_profile_id", e))?;
        if id == DEFAULT_PROFILE_ID {
            return Err(invalid_profile(
                "cannot_delete_default_profile",
                "the default profile cannot be deleted",
            ));
        }
        let mut reg = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if reg.active_profile_id == id {
            return Err(MaaError::new(
                MaaCode::InvalidState,
                "cannot delete the currently active profile; switch to another profile first",
            )
            .context(json!({ "reason_code": "profile_is_active" })));
        }
        let idx = reg
            .profiles
            .iter()
            .position(|p| p.id == id)
            .ok_or_else(|| {
                MaaError::new(MaaCode::NotFound, format!("profile not found: {id}"))
                    .context(json!({ "reason_code": "profile_not_found" }))
            })?;
        let removed = reg.profiles.remove(idx);
        let reg_val = serde_json::to_value(&*reg)?;
        let seq = self.tmp_seq.fetch_add(1, Ordering::Relaxed);
        atomic_write_json(&self.registry_path, &reg_val, seq)?;
        Ok(removed)
    }

    pub fn set_active(&self, id: &str) -> Result<ProfileConfig, MaaError> {
        let mut reg = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(cfg) = reg.profiles.iter().find(|p| p.id == id).cloned() else {
            return Err(
                MaaError::new(MaaCode::NotFound, format!("profile not found: {id}"))
                    .context(json!({ "reason_code": "profile_not_found" })),
            );
        };
        reg.active_profile_id = id.to_string();
        let reg_val = serde_json::to_value(&*reg)?;
        let seq = self.tmp_seq.fetch_add(1, Ordering::Relaxed);
        atomic_write_json(&self.registry_path, &reg_val, seq)?;
        Ok(cfg)
    }

    pub fn update_rotation_policy(
        &self,
        policy: RotationPolicy,
    ) -> Result<RotationPolicy, MaaError> {
        let mut reg = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        reg.rotation = policy.clone();
        let reg_val = serde_json::to_value(&*reg)?;
        let seq = self.tmp_seq.fetch_add(1, Ordering::Relaxed);
        atomic_write_json(&self.registry_path, &reg_val, seq)?;
        Ok(policy)
    }
}
