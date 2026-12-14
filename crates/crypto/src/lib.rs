//! Algorithm-agile, post-quantum signature layer for the chain.
//!
//! Every signature scheme implements [`Scheme`] and is registered in
//! [`SCHEMES`]. A transaction carries a one-byte scheme id, so schemes can be
//! added or retired without touching the rest of the chain.
//!
//! ```text
//! wire format:  [ scheme id: 1 byte ][ public key ][ signature ]
//! ```
//!
//! The [`Verifier`] sits on top and makes verification fast: parallel
//! batches, a decoded-key cache, and a verified-transaction cache.
//!
//! # Adding a scheme
//!
//! 1. Copy `src/schemes/slh_dsa.rs` to a new file and adapt it.
//! 2. Declare the module and a fresh id in `src/schemes/mod.rs`.
//! 3. Add one line to [`SCHEMES`] below.
//!
//! The tests and the benchmark pick it up automatically.

pub mod cache;
pub mod error;
pub mod scheme;
pub mod schemes;
pub mod verifier;
pub mod wire;

pub use error::{Error, Result};
pub use scheme::{PreparedKey, Scheme, Signer};
pub use verifier::{Config, SignedTx, Stats, Verifier};

use schemes::{ed25519::Ed25519, fn_dsa::FnDsa, ml_dsa, slh_dsa::SlhDsa};

/// Domain-separation context bound into every signature.
/// Bump the version suffix to invalidate all existing signatures.
pub const CTX: &[u8] = b"pqchain/tx/v0";

/// Every signature scheme the chain understands.
pub static SCHEMES: &[&dyn Scheme] = &[&Ed25519, &FnDsa, ml_dsa::DEFAULT_BACKEND, &SlhDsa];

/// Looks up a registered scheme by its wire id.
pub fn scheme_by_id(id: u8) -> Result<&'static dyn Scheme> {
    SCHEMES
        .iter()
        .copied()
        .find(|scheme| scheme.id() == id)
        .ok_or(Error::UnknownScheme(id))
}
