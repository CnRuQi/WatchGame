use thiserror::Error;

pub type Result<T> = std::result::Result<T, StorageError>;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("storage io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("storage json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("session not found: {0}")]
    SessionNotFound(i64),
    #[error("storage writer channel closed")]
    ChannelClosed,
    #[error("storage writer queue is full")]
    QueueFull,
    #[error("storage writer thread terminated unexpectedly")]
    WorkerTerminated,
    #[error("invalid storage argument: {0}")]
    InvalidArgument(String),
}
