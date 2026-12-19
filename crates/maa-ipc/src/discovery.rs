//! Discovery file handling (`<runtime>/maa-rs/daemon.json`, override with `MAA_RS_DAEMON`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 1;

/// Default per-user runtime directory.
pub fn default_runtime_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            return PathBuf::from(local).join("maa-rs");
        }
        std::env::temp_dir().join("maa-rs")
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR") {
            if !xdg.is_empty() {
                return PathBuf::from(xdg).join("maa-rs");
            }
        }
        let user = std::env::var("USER").unwrap_or_else(|_| "user".to_string());
        std::env::temp_dir().join(format!("maa-rs-{user}"))
    }
}

/// Discovery file path: `MAA_RS_DAEMON` if set, otherwise `<runtime>/maa-rs/daemon.json`.
pub fn discovery_path() -> PathBuf {
    if let Ok(p) = std::env::var("MAA_RS_DAEMON") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    default_runtime_dir().join("daemon.json")
}

/// Runtime directory that contains the discovery file (and `last_error.json`).
pub fn runtime_dir_for(path: &Path) -> PathBuf {
    path.parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn last_error_path() -> PathBuf {
    runtime_dir_for(&discovery_path()).join("last_error.json")
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiscoveryFile {
    pub schema_version: u32,
    pub pid: u32,
    pub version: String,
    pub protocol_version: u32,
    pub ws_url: String,
    pub token: String,
    pub started_at: String,
}

impl DiscoveryFile {
    pub fn read(path: &Path) -> Result<Self, String> {
        let text =
            std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("parse {}: {e}", path.display()))
    }

    pub fn write(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())? + "\n";
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)
                .map_err(|e| format!("create {}: {e}", tmp.display()))?;
            f.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
            f.sync_all().ok();
        }
        #[cfg(not(unix))]
        {
            std::fs::write(&tmp, &text).map_err(|e| e.to_string())?;
        }
        std::fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))?;
        Ok(())
    }

    pub fn remove(path: &Path) {
        let _ = std::fs::remove_file(path);
    }
}

/// Writes `last_error.json` (single source of truth for GUI error pages).
pub fn write_last_error(
    exit_code: i32,
    error: &str,
    message: &str,
    detail: Option<serde_json::Value>,
) {
    let path = last_error_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let body = serde_json::json!({
        "ts": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "exit_code": exit_code,
        "error": error,
        "message": message,
        "detail": detail,
    });
    let _ = std::fs::write(
        &path,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&body).unwrap_or_default()
        ),
    );
}
