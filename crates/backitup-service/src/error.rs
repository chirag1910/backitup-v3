use backitup_connectors::ConnectorError;
use backitup_core::CoreError;
use backitup_engine::EngineError;
use backitup_store::StoreError;

#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Engine(#[from] EngineError),
    #[error(transparent)]
    Connector(#[from] ConnectorError),
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error("file error: {0}")]
    Io(#[from] std::io::Error),
    #[error("configuration: {0}")]
    Config(String),
    #[error("add at least one file or folder under Sources first")]
    NoSources,
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("scheduler: {0}")]
    Scheduler(String),
    /// Writing would lose history that may not be anywhere else.
    #[error("{0}")]
    DifferentHistory(String),
}

pub type Result<T> = std::result::Result<T, ServiceError>;
