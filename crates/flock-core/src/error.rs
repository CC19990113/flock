use thiserror::Error;

#[derive(Debug, Error)]
pub enum FlockError {
    #[error("permission denied: {0}")]
    PermissionDenied(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("invalid request: {0}")]
    InvalidRequest(String),

    #[error("autonomous hop limit exceeded ({hops} >= {max_hops})")]
    HopLimitExceeded { hops: u32, max_hops: u32 },

    #[error("echo guard triggered: {0}")]
    EchoGuard(String),

    #[error("flock is globally paused")]
    GloballyPaused,

    #[error("module '{module}' required: {message} (install: {install_hint})")]
    ModuleRequired {
        module: String,
        message: String,
        install_hint: String,
    },

    #[error("storage error: {0}")]
    Storage(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("internal error: {0}")]
    Internal(String),
}

pub type Result<T> = std::result::Result<T, FlockError>;
