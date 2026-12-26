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
        if let Some(parent) = parent_dir_to_create(path) {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())? + "\n";
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "daemon.json".to_string());
        let nonce = format!("{:016x}", rand::random::<u64>());
        let tmp_name = format!(".{file_name}.{}.{nonce}.tmp", std::process::id());
        let tmp = match parent_dir_to_create(path) {
            Some(p) => p.join(tmp_name),
            None => PathBuf::from(tmp_name),
        };
        let write_res = (|| -> std::io::Result<()> {
            use std::io::Write;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all().ok();
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("create {}: {e}", tmp.display()));
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("rename {}: {e}", path.display()));
        }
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
    if let Some(parent) = parent_dir_to_create(&path) {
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

fn parent_dir_to_create(path: &Path) -> Option<&Path> {
    path.parent().filter(|p| !p.as_os_str().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_discovery(pid: u32) -> DiscoveryFile {
        DiscoveryFile {
            schema_version: 1,
            pid,
            version: "0.1.0".to_string(),
            protocol_version: PROTOCOL_VERSION,
            ws_url: "ws://127.0.0.1:18080/rpc".to_string(),
            token: "secret-token".to_string(),
            started_at: "2026-12-26T00:00:00.000Z".to_string(),
        }
    }

    #[test]
    fn f_p2_111_relative_parent_skipped_and_private_mode_enforced() {
        assert!(parent_dir_to_create(Path::new("daemon.json")).is_none());
        assert_eq!(
            parent_dir_to_create(Path::new("sub/daemon.json")),
            Some(Path::new("sub"))
        );

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("daemon.json");
        let disc = sample_discovery(42);
        disc.write(&target).expect("atomic write should succeed");
        assert_eq!(DiscoveryFile::read(&target).unwrap(), disc);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn f_p2_111_concurrent_writes_succeed_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("daemon.json");
        let mut handles = Vec::new();
        for i in 0..8u32 {
            let p = target.clone();
            handles.push(std::thread::spawn(move || {
                sample_discovery(100 + i).write(&p)
            }));
        }
        for h in handles {
            h.join().unwrap().expect("concurrent write should succeed");
        }
        let parsed = DiscoveryFile::read(&target).expect("final discovery must parse");
        assert!((100..108).contains(&parsed.pid));
        let leftover_tmps = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(leftover_tmps, 0);
    }
}
