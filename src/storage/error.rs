use std::io;

/// A storage operation failed. Backend errors retain their source.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Local I/O failed.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// A remote object was not found.
    #[error("Storage object not found: {0}")]
    NotFound(String),
    /// Invalid configuration or object path.
    #[error("Invalid storage configuration or path: {0}")]
    Invalid(String),
    /// This operation needs an unavailable backend or capability.
    #[error("Unsupported storage operation: {0}")]
    Unsupported(String),
    /// A remote backend failed.
    #[error("Storage backend failed: {0}")]
    Backend(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// Reading the object would exceed the configured limit.
    #[error("Storage read exceeds the {0}-byte limit")]
    ReadLimit(u64),
    /// JSON decoding failed.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl Error {
    /// Whether the operation failed because an object does not exist.
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound(_)) || matches!(self, Self::Io(error) if error.kind() == io::ErrorKind::NotFound)
    }
}

/// Result of a storage operation.
pub type Result<T> = std::result::Result<T, Error>;
