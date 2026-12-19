//! Qwill's peer-to-peer layer.
//!
//! ```text
//!   TCP ── handshake (ML-KEM-768 key exchange, ML-DSA node identities) ──
//!       └─ encrypted frames (ChaCha20-Poly1305, one key per direction)
//!            └─ messages: status, transactions, proposals, votes, blocks, peers
//! ```
//!
//! Dev notes:
//! - **Post-quantum end to end.** Nodes agree on keys with ML-KEM-768 (FIPS
//!   203) and prove who they are with ML-DSA (FIPS 204), the same signature
//!   scheme the chain uses. ChaCha20-Poly1305 with 256-bit keys needs nothing
//!   new against a quantum computer (Grover only halves the key strength).
//!   There is no classical (X25519) half: the chain's pitch is that nothing
//!   in it rests on elliptic curves.
//! - **Our own small protocol, not libp2p**: a few hundred lines to audit
//!   instead of a large dependency tree whose cryptography is classical.
//! - **Forward secrecy:** every connection makes a fresh ML-KEM key pair, so
//!   a node key stolen later does not open recorded traffic.
//! - Everything a node sends that matters (transactions, blocks, votes) is
//!   signed already; encryption keeps the links private and makes a peer's
//!   identity something it has to prove, not claim.

pub mod engine;
pub mod handshake;
pub mod identity;
pub mod message;
pub mod node;
pub mod secure;

pub use handshake::{accept, connect, Handshake};
pub use identity::{NodeId, NodeKey};
pub use message::Message;
pub use secure::{SecureReader, SecureWriter};

/// What can go wrong on a link. Any error closes the connection.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("network: {0}")]
    Io(#[from] std::io::Error),
    #[error("handshake: {0}")]
    Handshake(&'static str),
    #[error("the peer is on another chain")]
    WrongChain,
    #[error("the peer is not the node it was expected to be")]
    WrongPeer,
    #[error("a frame failed its check (tampered, replayed or out of order)")]
    BadFrame,
    #[error("a frame of {0} bytes is over the limit")]
    TooBig(usize),
    #[error("a message did not read: {0}")]
    BadMessage(&'static str),
    #[error("crypto: {0}")]
    Crypto(String),
}

pub type Result<T> = std::result::Result<T, Error>;
