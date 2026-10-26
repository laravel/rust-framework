use std::io;

/// A storage operation failed. Backend errors retain their source.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Local I/O failed.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// A remote object was not found.
    #[error("storage object not found: {0}")]
    NotFound(String),
    /// No disk has this name.
    #[error("disk `{0}` isn't defined")]
    UnknownDisk(String),
    /// A path can't name an object for this operation.
    #[error("storage path `{path}` is invalid: {reason}")]
    InvalidPath {
        /// The path as given.
        path: String,
        /// Why it's invalid.
        reason: String,
    },
    /// A disk's configuration is invalid.
    #[error("the disk configuration is invalid: {reason}")]
    Config {
        /// What's wrong with it.
        reason: String,
        /// The underlying error, such as a URL parse error.
        #[source]
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
    },
    /// This operation needs an unavailable backend or capability.
    #[error("unsupported storage operation: {0}")]
    Unsupported(String),
    /// A remote backend failed.
    #[error("storage backend failed")]
    Backend(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// Reading the object would exceed the configured limit.
    #[error("storage read exceeds the {0}-byte limit")]
    ReadLimit(u64),
    /// JSON decoding failed.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl Error {
    pub(crate) fn invalid_path(path: &str, reason: impl Into<String>) -> Self {
        Self::InvalidPath {
            path: path.to_owned(),
            reason: reason.into(),
        }
    }

    pub(crate) fn config(reason: impl Into<String>) -> Self {
        Self::Config {
            reason: reason.into(),
            source: None,
        }
    }

    /// Whether the operation failed because an object does not exist.
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound(_)) || matches!(self, Self::Io(error) if error.kind() == io::ErrorKind::NotFound)
    }
}

/// Result of a storage operation.
pub type Result<T> = std::result::Result<T, Error>;
