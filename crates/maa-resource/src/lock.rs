use serde::{Deserialize, Serialize};

/// Parsed `resource.lock` (pinned upstream resource snapshot, test set and OCR digests).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceLock {
    pub upstream: UpstreamLock,
    pub testset: TestsetLock,
    pub ocr: OcrLock,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpstreamLock {
    pub repo: String,
    pub branch: String,
    pub commit: String,
    pub resource_path: String,
    #[serde(default)]
    pub clients: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestsetLock {
    pub repo: String,
    pub commit: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrLock {
    pub det_version: String,
    #[serde(default)]
    pub det_onnx_sha256: Option<String>,
    pub rec_version: String,
    pub rec_onnx_sha256: String,
    pub rec_keys_sha256: String,
    #[serde(default)]
    pub onnxruntime: Option<String>,
}

impl ResourceLock {
    pub fn from_path(path: &std::path::Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        toml::from_str(&text).map_err(|e| e.to_string())
    }
}
