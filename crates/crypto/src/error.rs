use thiserror::Error;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum Error {
    #[error("unknown signature scheme id {0}")]
    UnknownScheme(u8),

    #[error("wrong length: expected {expected} bytes, got {got}")]
    BadLength { expected: usize, got: usize },

    #[error("malformed public key")]
    BadKey,

    #[error("signature verification failed")]
    BadSignature,

    /// The underlying crypto library failed (e.g. RNG or internal error).
    #[error("crypto backend error: {0}")]
    Backend(&'static str),
}
