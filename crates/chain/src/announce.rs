//! Rotation announcements: how an account tells the chain "my vote key is
//! changing".
//!
//! ```text
//! announcement = [ seq: 4 ][ activation slot: 8 ][ new vote key: 33 ][ identity signature ]
//!                                                                    (scheme id, public key, signature)
//! signed bytes = "qwill/rotate/v0" || seq || activation slot || new vote key
//! ```
//!
//! Dev notes:
//! - **The account's identity key signs, not the vote key.** The identity key
//!   is the root of trust: it is your address. It signs rarely (only for
//!   rotations and your own transactions) so it can be kept cold. The vote
//!   key signs every slot and is the one that wears out and gets replaced.
//! - **What the signature proves:** whoever controls this address wants this
//!   vote key active from this slot. The address is a hash of the signing
//!   public key, so no other account can announce for you.
//! - **`seq` orders announcements and stops replays.** It must be exactly one
//!   more than the account's last accepted announcement. An old announcement
//!   replayed later has the wrong `seq`.
//! - **Not built:** proof that the new vote key is really held by the
//!   announcer (the new key could sign the announcement too). It matters
//!   once votes are aggregated or stake is slashed. For plain per-validator
//!   votes, announcing a key you do not hold only hurts yourself: a vote
//!   names its voter (`block.rs`), so a copied signature does not verify for
//!   you, and a key another account already holds is refused (`votekeys.rs`).
//! - The identity scheme must be quantum-safe; Ed25519 is refused.

use crate::address::address_of;
use crate::error::{Error, Result};
use crate::settings::ANNOUNCE_DOMAIN;
use qwill_contracts::Address;
use qwill_crypto::{wire, Scheme, Signer};
use qwill_votes::{PublicKey, PUBLIC_KEY_LEN};

/// Bytes before the identity signature: seq + activation slot + vote key.
const HEADER_LEN: usize = 4 + 8 + PUBLIC_KEY_LEN;

/// An announcement whose signature has been checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    /// The account that announced (derived from the signing key).
    pub account: Address,
    pub seq: u32,
    /// The first chain slot the new key signs for.
    pub activation_slot: u64,
    pub vote_key: PublicKey,
}

/// Builds and signs an announcement with the account's identity key.
pub fn build(
    scheme: &dyn Scheme,
    identity: &mut dyn Signer,
    seq: u32,
    activation_slot: u64,
    vote_key: &PublicKey,
) -> Result<Vec<u8>> {
    let header = header(seq, activation_slot, vote_key);
    let signature = identity.sign(&signed_bytes(&header))?;
    let wire = wire::encode(scheme, &identity.public_key(), &signature);
    Ok([header, wire].concat())
}

/// Checks the signature and returns what the announcement says.
pub fn verify(bytes: &[u8]) -> Result<Verified> {
    if bytes.len() <= HEADER_LEN {
        return Err(Error::Malformed("announcement"));
    }
    let (header, wire_bytes) = bytes.split_at(HEADER_LEN);

    let (scheme, public_key, signature) = wire::parse(wire_bytes)?;
    if !scheme.quantum_safe() {
        return Err(Error::WeakScheme(scheme.name()));
    }
    scheme.verify(public_key, &signed_bytes(header), signature)?;

    let vote_key =
        PublicKey::from_bytes(&header[12..]).map_err(|error| Error::VoteKey(error.to_string()))?;
    Ok(Verified {
        account: address_of(scheme.id(), public_key),
        seq: u32::from_le_bytes(header[..4].try_into().expect("4 bytes")),
        activation_slot: u64::from_le_bytes(header[4..12].try_into().expect("8 bytes")),
        vote_key,
    })
}

fn header(seq: u32, activation_slot: u64, vote_key: &PublicKey) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN);
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&activation_slot.to_le_bytes());
    out.extend_from_slice(&vote_key.to_bytes());
    out
}

fn signed_bytes(header: &[u8]) -> Vec<u8> {
    [ANNOUNCE_DOMAIN, header].concat()
}
