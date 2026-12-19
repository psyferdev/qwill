//! A node's identity: an ML-DSA key that signs its handshakes.
//!
//! Dev notes:
//! - A node id is the hash of its public key, shown as `0x` + 64 hex digits.
//!   A peer address can pin it (`ID@HOST:PORT`): the handshake then fails
//!   unless the far end proves it holds that key.
//! - The node key is not the validator's identity or vote key. It only
//!   authenticates links, so losing it costs nothing but a new id.

use crate::{Error, Result};
use qwill_crypto::schemes::ml_dsa::DEFAULT_BACKEND;
use qwill_crypto::Signer;
use std::fmt;

/// Hash of a node's public key.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub [u8; 32]);

impl NodeId {
    pub fn of(public_key: &[u8]) -> Self {
        Self(qwill_chain::shake::<32>(
            "qwill/net/node-id/v1",
            &[public_key],
        ))
    }

    /// Reads `0x` + 64 hex digits.
    pub fn parse(text: &str) -> Option<Self> {
        let hex = text.strip_prefix("0x").unwrap_or(text);
        if hex.len() != 64 {
            return None;
        }
        let mut out = [0u8; 32];
        for (i, byte) in out.iter_mut().enumerate() {
            *byte = u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
        }
        Some(Self(out))
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "0x")?;
        for b in self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = self.to_string();
        write!(f, "{}…{}", &text[..10], &text[text.len() - 6..])
    }
}

/// A node's signing key.
pub struct NodeKey {
    signer: Box<dyn Signer>,
    public: Vec<u8>,
    seed: zeroize::Zeroizing<[u8; 32]>,
}

impl NodeKey {
    /// From a 32-byte seed (kept by the node, like its journal's secret).
    pub fn from_seed(seed: &[u8; 32]) -> Result<Self> {
        let signer = DEFAULT_BACKEND
            .generate_from_seed(seed)
            .map_err(|e| Error::Crypto(e.to_string()))?;
        let public = signer.public_key();
        Ok(Self {
            signer,
            public,
            seed: zeroize::Zeroizing::new(*seed),
        })
    }

    /// Another handle on the same key, so handshakes on several
    /// connections can sign at once.
    pub fn fork(&self) -> Result<Self> {
        Self::from_seed(&self.seed)
    }

    pub fn id(&self) -> NodeId {
        NodeId::of(&self.public)
    }

    pub fn public_key(&self) -> &[u8] {
        &self.public
    }

    pub(crate) fn sign(&mut self, message: &[u8]) -> Result<Vec<u8>> {
        self.signer
            .sign(message)
            .map_err(|e| Error::Crypto(e.to_string()))
    }
}

/// Checks `signature` by `public_key` over `message`.
pub(crate) fn verify(public_key: &[u8], message: &[u8], signature: &[u8]) -> Result<()> {
    DEFAULT_BACKEND
        .verify(public_key, message, signature)
        .map_err(|_| Error::Handshake("a signature did not verify"))
}
