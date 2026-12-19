//! A Merkle tree over sorted key-value leaves: what the state root is made of.
//!
//! ```text
//!   leaf  = SHAKE("qwill/merkle/leaf/v1",  len(key) as u32 LE || key || value)
//!   node  = SHAKE("qwill/merkle/node/v1",  left || right)
//!   empty = SHAKE("qwill/merkle/empty/v1", nothing)
//! ```
//!
//! Dev notes:
//! - **The shape is RFC 6962's** (Certificate Transparency): `n` leaves split
//!   at the largest power of two below `n`, left part first. Every tree has
//!   exactly one shape, so a root names one list of leaves.
//! - **Hash-based on purpose.** Commitments built on elliptic curves (Verkle
//!   trees, KZG) would be the one thing in the chain a quantum computer could
//!   forge. SHAKE256 is not.
//! - **Leaves are sorted by key and keys are unique**, so a key that is absent
//!   can be proven absent: its neighbours are adjacent leaves (`prove` gives
//!   both, or the one at an end).
//! - Domain separation keeps a leaf from ever hashing like a node, and the key
//!   length prefix keeps `(ab, c)` from hashing like `(a, bc)`.

use crate::hash::{shake, Hash};

const LEAF: &str = "qwill/merkle/leaf/v1";
const NODE: &str = "qwill/merkle/node/v1";
const EMPTY: &str = "qwill/merkle/empty/v1";

pub fn leaf_hash(key: &[u8], value: &[u8]) -> Hash {
    let len = u32::try_from(key.len()).unwrap_or(u32::MAX).to_le_bytes();
    shake(LEAF, &[&len, key, value])
}

pub fn node_hash(left: &Hash, right: &Hash) -> Hash {
    shake(NODE, &[left, right])
}

pub fn empty_root() -> Hash {
    shake(EMPTY, &[])
}

/// The largest power of two strictly below `n` (`n` >= 2).
fn split(n: usize) -> usize {
    let mut k = 1;
    while k * 2 < n {
        k *= 2;
    }
    k
}

/// The root over leaf hashes, in order.
pub fn root_of_hashes(hashes: &[Hash]) -> Hash {
    match hashes.len() {
        0 => empty_root(),
        1 => hashes[0],
        n => {
            let k = split(n);
            node_hash(&root_of_hashes(&hashes[..k]), &root_of_hashes(&hashes[k..]))
        }
    }
}

/// The root over `leaves`, which must be sorted by key with no key twice.
pub fn root(leaves: &[(Vec<u8>, Vec<u8>)]) -> Hash {
    debug_assert!(
        leaves.windows(2).all(|w| w[0].0 < w[1].0),
        "sorted, unique keys"
    );
    let hashes: Vec<Hash> = leaves.iter().map(|(k, v)| leaf_hash(k, v)).collect();
    root_of_hashes(&hashes)
}

/// The hashes beside the path from leaf `index` up to the root, lowest first.
pub fn path(hashes: &[Hash], index: usize) -> Vec<Hash> {
    let mut out = Vec::new();
    collect_path(hashes, index, &mut out);
    out.reverse();
    out
}

fn collect_path(hashes: &[Hash], index: usize, out: &mut Vec<Hash>) {
    let n = hashes.len();
    if n <= 1 {
        return;
    }
    let k = split(n);
    if index < k {
        out.push(root_of_hashes(&hashes[k..]));
        collect_path(&hashes[..k], index, out);
    } else {
        out.push(root_of_hashes(&hashes[..k]));
        collect_path(&hashes[k..], index - k, out);
    }
}

/// The root a leaf hash at `index` of a tree of `size` leaves gives with
/// `path` (from `path`), or `None` if the path is the wrong length.
pub fn root_from_path(leaf: Hash, index: usize, size: usize, path: &[Hash]) -> Option<Hash> {
    if index >= size {
        return None;
    }
    // Walk down from the root to learn, at each level, which side the leaf
    // is on; then fold the path back up.
    let mut sides = Vec::new();
    let (mut n, mut i) = (size, index);
    while n > 1 {
        let k = split(n);
        if i < k {
            sides.push(true); // the leaf is on the left
            n = k;
        } else {
            sides.push(false);
            i -= k;
            n -= k;
        }
    }
    if sides.len() != path.len() {
        return None;
    }
    let mut acc = leaf;
    for (sibling, left) in path.iter().zip(sides.iter().rev()) {
        acc = if *left {
            node_hash(&acc, sibling)
        } else {
            node_hash(sibling, &acc)
        };
    }
    Some(acc)
}

/// Proof that a key holds a value, or holds nothing, in a tree of sorted leaves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Proof {
    /// The key is leaf `index` of `size`.
    Present {
        index: usize,
        size: usize,
        path: Vec<Hash>,
    },
    /// The key is not there: these are the leaves just below and just above
    /// where it would sort (one is `None` at an end; both in an empty tree).
    Absent {
        size: usize,
        below: Option<Neighbour>,
        above: Option<Neighbour>,
    },
}

/// A leaf next to where an absent key would be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Neighbour {
    pub key: Vec<u8>,
    pub value: Vec<u8>,
    pub index: usize,
    pub path: Vec<Hash>,
}

/// Proves what `key` holds among sorted `leaves`.
pub fn prove(leaves: &[(Vec<u8>, Vec<u8>)], key: &[u8]) -> (Option<Vec<u8>>, Proof) {
    let hashes: Vec<Hash> = leaves.iter().map(|(k, v)| leaf_hash(k, v)).collect();
    let size = leaves.len();
    match leaves.binary_search_by(|(k, _)| k.as_slice().cmp(key)) {
        Ok(index) => (
            Some(leaves[index].1.clone()),
            Proof::Present {
                index,
                size,
                path: path(&hashes, index),
            },
        ),
        Err(at) => {
            let neighbour = |index: usize| Neighbour {
                key: leaves[index].0.clone(),
                value: leaves[index].1.clone(),
                index,
                path: path(&hashes, index),
            };
            (
                None,
                Proof::Absent {
                    size,
                    below: at.checked_sub(1).map(neighbour),
                    above: (at < size).then(|| neighbour(at)),
                },
            )
        }
    }
}

/// Checks that, under `root`, `key` holds `value` (`None`: holds nothing).
pub fn verify(root: &Hash, key: &[u8], value: Option<&[u8]>, proof: &Proof) -> bool {
    match (value, proof) {
        (Some(value), Proof::Present { index, size, path }) => {
            root_from_path(leaf_hash(key, value), *index, *size, path).as_ref() == Some(root)
        }
        (None, Proof::Absent { size, below, above }) => {
            let fits = |n: &Neighbour| {
                root_from_path(leaf_hash(&n.key, &n.value), n.index, *size, &n.path).as_ref()
                    == Some(root)
            };
            match (below, above) {
                (None, None) => *size == 0 && *root == empty_root(),
                (Some(b), None) => fits(b) && b.key.as_slice() < key && b.index + 1 == *size,
                (None, Some(a)) => fits(a) && key < a.key.as_slice() && a.index == 0,
                (Some(b), Some(a)) => {
                    fits(b)
                        && fits(a)
                        && b.key.as_slice() < key
                        && key < a.key.as_slice()
                        && b.index + 1 == a.index
                }
            }
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaves(n: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        (0..n)
            .map(|i| (format!("k{:04}", i * 2).into_bytes(), vec![i as u8; i % 5]))
            .collect()
    }

    #[test]
    fn every_present_key_proves_and_a_changed_value_does_not() {
        for n in 1..40 {
            let l = leaves(n);
            let r = root(&l);
            for (key, value) in &l {
                let (found, proof) = prove(&l, key);
                assert_eq!(found.as_ref(), Some(value));
                assert!(verify(&r, key, Some(value), &proof), "n={n}");
                assert!(!verify(&r, key, Some(b"other"), &proof));
                assert!(!verify(&r, key, None, &proof));
            }
        }
    }

    #[test]
    fn every_absent_key_proves_absent_and_cannot_be_faked_present() {
        for n in 0..25 {
            let l = leaves(n);
            let r = root(&l);
            // Keys between, before and after the real ones.
            for i in 0..=n {
                for key in [
                    format!("k{:04}", i * 2 + 1),
                    format!("a{i}"),
                    format!("z{i}"),
                ] {
                    let (found, proof) = prove(&l, key.as_bytes());
                    assert!(found.is_none());
                    assert!(verify(&r, key.as_bytes(), None, &proof), "n={n} {key}");
                    assert!(!verify(&r, key.as_bytes(), Some(b""), &proof));
                }
            }
        }
    }

    #[test]
    fn an_absence_proof_cannot_skip_a_leaf() {
        let l = leaves(8);
        let r = root(&l);
        // Claim k0005 is absent using k0002 and k0006 as "neighbours": they
        // are not adjacent (k0004 sits between), so it must fail.
        let (_, Proof::Absent { size, .. }) = prove(&l, b"k0005") else {
            panic!()
        };
        let (_, Proof::Present { path: p2, .. }) = prove(&l, b"k0002") else {
            panic!()
        };
        let (_, Proof::Present { path: p6, .. }) = prove(&l, b"k0006") else {
            panic!()
        };
        let fake = Proof::Absent {
            size,
            below: Some(Neighbour {
                key: b"k0002".to_vec(),
                value: l[1].1.clone(),
                index: 1,
                path: p2,
            }),
            above: Some(Neighbour {
                key: b"k0006".to_vec(),
                value: l[3].1.clone(),
                index: 3,
                path: p6,
            }),
        };
        assert!(!verify(&r, b"k0004", None, &fake), "k0004 is present");
    }

    #[test]
    fn the_shape_is_fixed_and_order_matters() {
        let l = leaves(5);
        assert_eq!(root(&l), root(&l));
        let mut changed = l.clone();
        changed[3].1.push(1);
        assert_ne!(root(&l), root(&changed));
        assert_eq!(root(&[]), empty_root());
        // A leaf never hashes like a node.
        let a = leaf_hash(b"a", b"");
        assert_ne!(root_of_hashes(&[a, a]), leaf_hash(&a, &a));
    }
}

// ── Proofs as bytes ─────────────────────────────────────────────────────
/// A plain writer/reader for proofs on the wire: lengths are u32
/// little-endian, numbers u64 little-endian.
#[derive(Default)]
pub(crate) struct Out(pub Vec<u8>);

impl Out {
    pub fn u64(&mut self, v: u64) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn bytes(&mut self, v: &[u8]) -> &mut Self {
        self.0
            .extend_from_slice(&u32::try_from(v.len()).unwrap_or(u32::MAX).to_le_bytes());
        self.0.extend_from_slice(v);
        self
    }
    pub fn opt(&mut self, v: Option<&[u8]>) -> &mut Self {
        match v {
            Some(v) => {
                self.0.push(1);
                self.bytes(v)
            }
            None => {
                self.0.push(0);
                self
            }
        }
    }
    pub fn hashes(&mut self, v: &[Hash]) -> &mut Self {
        self.u64(v.len() as u64);
        for h in v {
            self.0.extend_from_slice(h);
        }
        self
    }
}

pub(crate) struct In<'a>(pub &'a [u8]);

impl<'a> In<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        (self.0.len() >= n).then(|| {
            let (head, rest) = self.0.split_at(n);
            self.0 = rest;
            head
        })
    }
    pub fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    pub fn usize(&mut self) -> Option<usize> {
        usize::try_from(self.u64()?).ok()
    }
    pub fn bytes(&mut self) -> Option<Vec<u8>> {
        let n = u32::from_le_bytes(self.take(4)?.try_into().ok()?) as usize;
        Some(self.take(n)?.to_vec())
    }
    pub fn opt(&mut self) -> Option<Option<Vec<u8>>> {
        match *self.take(1)?.first()? {
            0 => Some(None),
            1 => Some(Some(self.bytes()?)),
            _ => None,
        }
    }
    pub fn hash(&mut self) -> Option<Hash> {
        self.take(32)?.try_into().ok()
    }
    pub fn hashes(&mut self) -> Option<Vec<Hash>> {
        let n = self.usize()?;
        // A path is at most 64 hashes deep.
        (n <= 64).then_some(())?;
        (0..n).map(|_| self.hash()).collect()
    }
    pub fn bytes_raw(&mut self, n: usize) -> Option<&'a [u8]> {
        self.take(n)
    }
    pub fn done(&self) -> bool {
        self.0.is_empty()
    }
}

impl Proof {
    pub(crate) fn write(&self, out: &mut Out) {
        match self {
            Self::Present { index, size, path } => {
                out.0.push(0);
                out.u64(*index as u64).u64(*size as u64).hashes(path);
            }
            Self::Absent { size, below, above } => {
                out.0.push(1);
                out.u64(*size as u64);
                for n in [below, above] {
                    match n {
                        Some(n) => {
                            out.0.push(1);
                            out.bytes(&n.key)
                                .bytes(&n.value)
                                .u64(n.index as u64)
                                .hashes(&n.path);
                        }
                        None => out.0.push(0),
                    }
                }
            }
        }
    }

    pub(crate) fn read(input: &mut In) -> Option<Self> {
        match *input.take(1)?.first()? {
            0 => Some(Self::Present {
                index: input.usize()?,
                size: input.usize()?,
                path: input.hashes()?,
            }),
            1 => {
                let size = input.usize()?;
                let mut side = || -> Option<Option<Neighbour>> {
                    match *input.take(1)?.first()? {
                        0 => Some(None),
                        1 => Some(Some(Neighbour {
                            key: input.bytes()?,
                            value: input.bytes()?,
                            index: input.usize()?,
                            path: input.hashes()?,
                        })),
                        _ => None,
                    }
                };
                let below = side()?;
                let above = side()?;
                Some(Self::Absent { size, below, above })
            }
            _ => None,
        }
    }
}
