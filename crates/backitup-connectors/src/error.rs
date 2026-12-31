#[derive(Debug, thiserror::Error)]
pub enum ConnectorError {
    #[error("file error: {0}")]
    Io(#[from] std::io::Error),
    #[error("network error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid URL: {0}")]
    Url(#[from] url::ParseError),
    #[error("connector configuration: {0}")]
    Config(String),
    #[error("authentication failed: {0}")]
    Auth(String),
    #[error("upload cancelled")]
    Cancelled,
    #[error("secure storage error: {0}")]
    Vault(String),
    /// There is no room at the destination. `free` is what was left, if known.
    #[error("{message}")]
    Full { message: String, free: Option<i64> },
    #[error("remote service returned HTTP {status}: {message}")]
    Remote { status: u16, message: String },
}
