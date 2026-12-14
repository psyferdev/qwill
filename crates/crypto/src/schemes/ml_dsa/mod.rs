//! ML-DSA-44 (FIPS 204, lattice-based): the conservative, well-standardized
//! choice.
//!
//! Two interchangeable implementations of the same algorithm. A signature from
//! one verifies under the other (checked in `tests/schemes.rs`).
//!
//! | Backend            | Notes                                                    |
//! |--------------------|----------------------------------------------------------|
//! | [`MlDsaFips204`]   | Pure Rust, simple, no SIMD.                              |
//! | [`MlDsaLibcrux`]   | Formally verified; AVX2 on x86 (detected at runtime), portable code elsewhere. |

mod backend_fips204;
mod backend_libcrux;

pub use backend_fips204::MlDsaFips204;
pub use backend_libcrux::MlDsaLibcrux;

use crate::scheme::Scheme;

/// The backend registered in `SCHEMES`. Change this one line to switch.
pub const DEFAULT_BACKEND: &dyn Scheme = &MlDsaLibcrux;
