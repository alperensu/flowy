use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Network,
    NotFound,
    Unavailable,
    RateLimited,
    Auth,
    Timeout,
    Other,
    /// The provider failed internally (e.g. a caught panic in its client library). Says
    /// nothing about the network or the item; callers may treat the item as unplayable.
    Internal,
}

#[derive(Debug, Clone, PartialEq, Error)]
#[error("{kind:?}: {message}")]
pub struct ProviderError {
    pub kind: ErrorKind,
    pub message: String,
    /// How long the server asked to wait (`Retry-After`) when `kind` is `RateLimited`.
    pub retry_after: Option<std::time::Duration>,
}

impl ProviderError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            retry_after: None,
        }
    }

    /// Adds the server's `Retry-After` wait.
    pub fn with_retry_after(mut self, after: Option<std::time::Duration>) -> Self {
        self.retry_after = after;
        self
    }
}

pub type ProviderResult<T> = Result<T, ProviderError>;
