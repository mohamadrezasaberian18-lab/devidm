use thiserror::Error;

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("network error: {0}")]
    Network(#[from] reqwest::Error),
    #[error("disk error: {0}")]
    Io(#[from] std::io::Error),
    #[error("server returned HTTP {0}")]
    Http(u16),
    #[error("the link has expired or access was denied (HTTP {0}); refresh the download address to continue")]
    LinkExpired(u16),
    #[error("the file on the server changed since the download started")]
    RemoteChanged,
    #[error("server sent an unexpected byte range")]
    BadRange,
    #[error("size mismatch: expected {expected} bytes, received {actual}")]
    SizeMismatch { expected: u64, actual: u64 },
    #[error("SHA-256 mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: String, actual: String },
    #[error("{0}")]
    InvalidRequest(String),
    #[error("invalid address: {0}")]
    InvalidUrl(String),
    #[error("unsupported protocol: {0}")]
    UnsupportedScheme(String),
    #[error("the server is limiting connections (HTTP {0})")]
    Throttled(u16),
    #[error("stalled: no data received for {0} seconds")]
    Stalled(u64),
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Media(String),
    #[error("the video tools (yt-dlp) are not installed yet")]
    MediaToolsMissing,
    #[error("this video is DRM-protected; Devidm does not bypass DRM")]
    Drm,
    #[error("{0}")]
    Hf(String),
}

impl EngineError {
    /// Transient failures worth retrying with backoff.
    pub fn is_retryable(&self) -> bool {
        match self {
            EngineError::Network(e) => !e.is_builder() && !e.is_redirect(),
            EngineError::Http(c) => *c >= 500 || *c == 408 || *c == 429,
            EngineError::Stalled(_) | EngineError::Throttled(_) => true,
            EngineError::Io(e) => matches!(
                e.kind(),
                std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::TimedOut
                    | std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::BrokenPipe
            ),
            _ => false,
        }
    }

    /// Short machine-readable code used by the UI's diagnostics view.
    pub fn code(&self) -> &'static str {
        match self {
            EngineError::Network(e) if e.is_timeout() => "timeout",
            EngineError::Network(e) if e.is_connect() => "connect",
            EngineError::Network(_) => "network",
            EngineError::Io(e) if is_disk_full(e) => "disk_full",
            EngineError::Io(_) => "disk",
            EngineError::Http(_) => "http",
            EngineError::LinkExpired(_) => "link_expired",
            EngineError::RemoteChanged => "remote_changed",
            EngineError::BadRange => "bad_range",
            EngineError::SizeMismatch { .. } => "size_mismatch",
            EngineError::ChecksumMismatch { .. } => "checksum",
            EngineError::InvalidRequest(_) => "invalid_request",
            EngineError::InvalidUrl(_) => "invalid_url",
            EngineError::UnsupportedScheme(_) => "unsupported",
            EngineError::Stalled(_) => "stalled",
            EngineError::Throttled(_) => "throttled",
            EngineError::Cancelled => "cancelled",
            EngineError::Media(_) => "media",
            EngineError::MediaToolsMissing => "media_tools_missing",
            EngineError::Drm => "drm",
            EngineError::Hf(_) => "huggingface",
        }
    }
}

fn is_disk_full(e: &std::io::Error) -> bool {
    // ERROR_DISK_FULL (112) / ERROR_HANDLE_DISK_FULL (39) on Windows, ENOSPC (28) on Unix.
    matches!(e.raw_os_error(), Some(112) | Some(39)) || (cfg!(unix) && e.raw_os_error() == Some(28))
}

pub type Result<T> = std::result::Result<T, EngineError>;
