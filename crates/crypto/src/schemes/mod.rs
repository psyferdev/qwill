//! One file per signature scheme.

pub mod ed25519;
pub mod fn_dsa;
pub mod ml_dsa;
pub mod slh_dsa;

/// Wire ids. Never renumber or reuse an id once a chain has used it.
pub mod ids {
    pub const ED25519: u8 = 0;
    pub const FN_DSA: u8 = 1;
    pub const ML_DSA: u8 = 2;
    pub const SLH_DSA: u8 = 3;
}
