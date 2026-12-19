use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Stable error codes shared by core, IPC, and trace records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum MaaCode {
    InvalidState,
    NotConnected,
    Busy,
    NotFound,
    ValidationFailed,
    InvalidParams,
    Timeout,
    DeviceError,
    ModelLoadFailed,
    ModelDigestMismatch,
    ResourceError,
    VisionError,
    OcrError,
    Io,
    Internal,
}

impl MaaCode {
    pub fn category(self) -> &'static str {
        match self {
            MaaCode::InvalidState | MaaCode::NotConnected | MaaCode::Busy => "state",
            MaaCode::NotFound => "lookup",
            MaaCode::ValidationFailed | MaaCode::InvalidParams => "validation",
            MaaCode::Timeout | MaaCode::DeviceError => "device",
            MaaCode::ModelLoadFailed | MaaCode::ModelDigestMismatch | MaaCode::ResourceError => {
                "resource"
            }
            MaaCode::VisionError | MaaCode::OcrError => "vision",
            MaaCode::Io => "io",
            MaaCode::Internal => "internal",
        }
    }

    pub fn default_retriable(self) -> bool {
        matches!(
            self,
            MaaCode::Timeout | MaaCode::DeviceError | MaaCode::Busy | MaaCode::Io
        )
    }
}

/// Serialisable error payload used by IPC errors and `StatusSnapshot.last_error`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MaaErrorData {
    pub maa_code: MaaCode,
    pub category: String,
    pub message: String,
    pub retriable: bool,
    pub context: serde_json::Value,
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("{code:?}: {message}")]
pub struct MaaError {
    pub code: MaaCode,
    pub message: String,
    pub retriable: bool,
    pub context: serde_json::Value,
}

impl MaaError {
    pub fn new(code: MaaCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retriable: code.default_retriable(),
            context: serde_json::Value::Null,
        }
    }

    pub fn retriable(mut self, retriable: bool) -> Self {
        self.retriable = retriable;
        self
    }

    pub fn context(mut self, context: serde_json::Value) -> Self {
        self.context = context;
        self
    }

    pub fn data(&self) -> MaaErrorData {
        MaaErrorData {
            maa_code: self.code,
            category: self.code.category().to_string(),
            message: self.message.clone(),
            retriable: self.retriable,
            context: self.context.clone(),
        }
    }
}

impl From<std::io::Error> for MaaError {
    fn from(e: std::io::Error) -> Self {
        MaaError::new(MaaCode::Io, e.to_string())
    }
}

impl From<serde_json::Error> for MaaError {
    fn from(e: serde_json::Error) -> Self {
        MaaError::new(MaaCode::InvalidParams, e.to_string())
    }
}

pub type MaaResult<T> = Result<T, MaaError>;
