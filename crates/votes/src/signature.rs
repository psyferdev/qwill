//! The public half: public keys, signatures, and verification.

use crate::error::{Error, Result};
use crate::hash::{message_digest, tree_node, Node};
use crate::{signature_len, wots, LEN, MAX_HEIGHT, N, PUBLIC_KEY_LEN};

// ── Public key ──────────────────────────────────────────────────────────
/// A vote key's public key: 33 bytes, whatever the number of slots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicKey {
    height: u8,
    pk_seed: Node,
    root: Node,
}

impl PublicKey {
    pub(crate) fn new(height: u8, pk_seed: Node, root: Node) -> Self {
        Self {
            height,
            pk_seed,
            root,
        }
    }

    /// Number of slots this key can sign for.
    pub fn capacity(&self) -> u32 {
        1 << self.height
    }

    /// Format: `[height: 1][pk_seed][root]`
    pub fn to_bytes(&self) -> [u8; PUBLIC_KEY_LEN] {
        let mut out = [0u8; PUBLIC_KEY_LEN];
        out[0] = self.height;
        out[1..1 + N].copy_from_slice(&self.pk_seed);
        out[1 + N..].copy_from_slice(&self.root);
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != PUBLIC_KEY_LEN {
            return Err(Error::Malformed);
        }
        let height = bytes[0];
        if height == 0 || height > MAX_HEIGHT {
            return Err(Error::InvalidHeight(height));
        }
        Ok(Self {
            height,
            pk_seed: bytes[1..1 + N].try_into().map_err(|_| Error::Malformed)?,
            root: bytes[1 + N..].try_into().map_err(|_| Error::Malformed)?,
        })
    }

    /// Checks that `signature` is a valid signature on `msg` for `slot`.
    pub fn verify(&self, slot: u32, msg: &[u8], signature: &Signature) -> Result<()> {
        if signature.slot != slot {
            return Err(Error::WrongSlot {
                expected: slot,
                got: signature.slot,
            });
        }
        if slot >= self.capacity() {
            return Err(Error::SlotOutOfRange {
                slot,
                capacity: self.capacity(),
            });
        }
        if signature.wots.len() != LEN || signature.auth_path.len() != self.height as usize {
            return Err(Error::Malformed);
        }

        // Rebuild the leaf from the WOTS+ signature, then climb to the root.
        let digest = message_digest(&self.pk_seed, &self.root, slot, msg);
        let mut node =
            wots::public_key_from_signature(&self.pk_seed, slot, &signature.wots, &digest);

        for (level, sibling) in signature.auth_path.iter().enumerate() {
            let index = slot >> level;
            let (parent_level, parent_index) = (level as u32 + 1, index >> 1);
            node = if index & 1 == 0 {
                tree_node(&self.pk_seed, parent_level, parent_index, &node, sibling)
            } else {
                tree_node(&self.pk_seed, parent_level, parent_index, sibling, &node)
            };
        }

        if node == self.root {
            Ok(())
        } else {
            Err(Error::BadSignature)
        }
    }
}

// ── Signature ───────────────────────────────────────────────────────────
/// A signature for one slot: the slot, a WOTS+ signature, and a Merkle path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    pub(crate) slot: u32,
    pub(crate) wots: Vec<Node>,
    pub(crate) auth_path: Vec<Node>,
}

impl Signature {
    pub fn slot(&self) -> u32 {
        self.slot
    }

    /// Format: `[slot: 4, little endian][WOTS+ values][Merkle path]`
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(signature_len(self.auth_path.len() as u8));
        out.extend_from_slice(&self.slot.to_le_bytes());
        for node in self.wots.iter().chain(&self.auth_path) {
            out.extend_from_slice(node);
        }
        out
    }

    /// Decodes a signature made under a key of the given tree height.
    pub fn from_bytes(bytes: &[u8], height: u8) -> Result<Self> {
        if height == 0 || height > MAX_HEIGHT || bytes.len() != signature_len(height) {
            return Err(Error::Malformed);
        }

        let (slot, rest) = bytes.split_at(4);
        let mut nodes = rest.chunks_exact(N).map(|chunk| {
            let mut node = [0u8; N];
            node.copy_from_slice(chunk);
            node
        });

        Ok(Self {
            slot: u32::from_le_bytes(slot.try_into().map_err(|_| Error::Malformed)?),
            wots: nodes.by_ref().take(LEN).collect(),
            auth_path: nodes.collect(),
        })
    }
}
