use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

fn default_true() -> bool {
    true
}

fn default_log_level() -> String {
    "info".to_string()
}

fn default_client_variant() -> String {
    "CN".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct OcrConfig {
    pub max_concurrency: usize,
    pub intra_threads: Option<usize>,
    pub preload: bool,
}

impl Default for OcrConfig {
    fn default() -> Self {
        Self {
            max_concurrency: 1,
            intra_threads: None,
            preload: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct VisionConfig {
    pub max_concurrency: usize,
}

impl Default for VisionConfig {
    fn default() -> Self {
        Self { max_concurrency: 2 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TraceConfig {
    pub keep_frames: usize,
    pub save_all_frames: bool,
    pub trace_dir: Option<String>,
}

impl Default for TraceConfig {
    fn default() -> Self {
        Self {
            keep_frames: 32,
            save_all_frames: false,
            trace_dir: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct DaemonConfig {
    pub keep_alive_on_gui_exit: bool,
    pub ws_port: u16,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            keep_alive_on_gui_exit: true,
            ws_port: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
#[serde(default)]
pub struct ConnectionConfig {
    pub adb_path: Option<String>,
    pub address: String,
    pub config: String,
}

/// Daemon/core configuration (`schemas/config.schema.json`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CoreConfig {
    pub resource_root: Option<String>,
    #[serde(default = "default_client_variant")]
    pub client_variant: String,
    #[serde(default = "default_log_level")]
    pub log_level: String,
    #[serde(default)]
    pub ocr: OcrConfig,
    #[serde(default)]
    pub vision: VisionConfig,
    #[serde(default)]
    pub trace: TraceConfig,
    #[serde(default)]
    pub daemon: DaemonConfig,
    pub connection: Option<ConnectionConfig>,
    #[serde(default = "default_true")]
    pub keep_artifacts: bool,
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            resource_root: None,
            client_variant: default_client_variant(),
            log_level: default_log_level(),
            ocr: OcrConfig::default(),
            vision: VisionConfig::default(),
            trace: TraceConfig::default(),
            daemon: DaemonConfig::default(),
            connection: None,
            keep_artifacts: true,
        }
    }
}
