//! Who is allowed to do what. Pick ONE per contract, as OpenZeppelin advises:
//!
//! | Module                          | Use it when                                  |
//! |---------------------------------|----------------------------------------------|
//! | [`Ownable`]                     | one account is in charge                     |
//! | [`AccessControl`]               | several jobs (mint, pause, ...), several people |

#[allow(unused_imports)]
use crate::prelude::*;
mod access_control;
mod ownable;

pub use access_control::{AccessControl, DEFAULT_ADMIN};
pub use ownable::Ownable;
