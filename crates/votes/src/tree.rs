//! The Merkle tree over all leaf public keys.
//!
//! Everything in here is public. Only the leaves are saved to disk: the upper
//! levels are cheap to rebuild, so saving them would only waste space.

use crate::error::{Error, Result};
use crate::hash::{tree_node, Node};
use crate::{MAX_HEIGHT, N};

/// Everything public that a validator must keep to resume signing after a
/// restart: the key's `pk_seed` and every leaf public key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicMaterial {
    pub pk_seed: Node,
    pub leaves: Vec<Node>,
}

impl PublicMaterial {
    /// Tree height, or an error if the leaf count is not a supported power of two.
    pub fn height(&self) -> Result<u8> {
        let count = self.leaves.len();
        if !count.is_power_of_two() {
            return Err(Error::Malformed);
        }
        let height = count.trailing_zeros() as u8;
        if height == 0 || height > MAX_HEIGHT {
            return Err(Error::InvalidHeight(height));
        }
        Ok(height)
    }

    /// Format: `[version: 1][pk_seed][leaf 0][leaf 1]...`
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(1 + N + self.leaves.len() * N);
        out.push(FORMAT_VERSION);
        out.extend_from_slice(&self.pk_seed);
        for leaf in &self.leaves {
            out.extend_from_slice(leaf);
        }
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let (&version, rest) = bytes.split_first().ok_or(Error::Malformed)?;
        if version != FORMAT_VERSION || rest.len() < N || !(rest.len() - N).is_multiple_of(N) {
            return Err(Error::Malformed);
        }

        let (pk_seed, leaves) = rest.split_at(N);
        let material = Self {
            pk_seed: pk_seed.try_into().map_err(|_| Error::Malformed)?,
            leaves: leaves
                .chunks_exact(N)
                .map(|chunk| chunk.try_into().map_err(|_| Error::Malformed))
                .collect::<Result<_>>()?,
        };
        material.height()?;
        Ok(material)
    }
}

const FORMAT_VERSION: u8 = 1;

/// All levels of the tree. `levels[0]` holds the leaves; the last level is the root.
pub struct Tree {
    levels: Vec<Vec<Node>>,
}

impl Tree {
    pub fn build(material: &PublicMaterial) -> Self {
        let mut levels = vec![material.leaves.clone()];

        while levels.last().is_some_and(|level| level.len() > 1) {
            let child_level = levels.len() as u32 - 1;
            let parents = levels[levels.len() - 1]
                .chunks_exact(2)
                .enumerate()
                .map(|(i, pair)| {
                    tree_node(
                        &material.pk_seed,
                        child_level + 1,
                        i as u32,
                        &pair[0],
                        &pair[1],
                    )
                })
                .collect();
            levels.push(parents);
        }
        Self { levels }
    }

    pub fn root(&self) -> Node {
        self.levels[self.levels.len() - 1][0]
    }

    /// The sibling at each level, bottom to top, proving `leaf` belongs to the root.
    pub fn auth_path(&self, leaf: u32) -> Vec<Node> {
        let height = self.levels.len() - 1;
        (0..height)
            .map(|level| self.levels[level][((leaf as usize) >> level) ^ 1])
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn material(height: u32) -> PublicMaterial {
        PublicMaterial {
            pk_seed: [7; N],
            leaves: (0..1u32 << height).map(|i| [i as u8; N]).collect(),
        }
    }

    #[test]
    fn material_roundtrips_through_bytes() {
        let original = material(3);
        let decoded = PublicMaterial::from_bytes(&original.to_bytes()).expect("decode");
        assert_eq!(decoded, original);
        assert_eq!(decoded.height().expect("height"), 3);
    }

    #[test]
    fn malformed_material_is_rejected() {
        let bytes = material(3).to_bytes();
        assert!(PublicMaterial::from_bytes(&[]).is_err());
        assert!(PublicMaterial::from_bytes(&bytes[..bytes.len() - 1]).is_err());

        let mut wrong_version = bytes;
        wrong_version[0] = 99;
        assert!(PublicMaterial::from_bytes(&wrong_version).is_err());
    }

    #[test]
    fn auth_path_has_one_sibling_per_level() {
        let tree = Tree::build(&material(4));
        for leaf in 0..16 {
            assert_eq!(tree.auth_path(leaf).len(), 4);
        }
    }
}
