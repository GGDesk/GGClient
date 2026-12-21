use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum UpdateError {
    #[error("configuration error: {0}")]
    Config(String),
    #[error("network error: {0}")]
    Network(String),
    #[error("HTTP status {0}")]
    HttpStatus(u16),
    #[error("invalid response: {0}")]
    InvalidResponse(String),
    #[error("sha256 checksum mismatch for downloaded executable")]
    ChecksumMismatch,
    #[error("download exceeds maximum size of {limit} bytes")]
    DownloadTooLarge { limit: u64 },
    #[error("io error: {0}")]
    Io(String),
    #[error("swap failed: {0}")]
    Swap(String),
    #[error("restart failed: {0}")]
    Restart(String),
}

impl From<std::io::Error> for UpdateError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}
