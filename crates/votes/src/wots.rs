//! WOTS+ one-time signatures (FIPS 205, algorithms 5 to 8).
//!
//! A key is `LEN` hash chains of `W` steps. To sign, reveal each chain at the
//! position given by one base-16 digit of the message digest. A checksum
//! digit block stops anyone from forging by hashing a revealed value further.

use crate::hash::{prf, thash, Adrs, Node, Seed};
use crate::{LEN, LEN1, LG_W, N, W};

/// Hashes `x` forward `steps` times along chain number `index`, starting at
/// position `start`.
fn chain(pk_seed: &Node, leaf: u32, index: usize, start: usize, steps: usize, mut x: Node) -> Node {
    for step in start..start + steps {
        x = thash(pk_seed, &Adrs::chain(leaf, index as u32, step as u32), &x);
    }
    x
}

/// The message digest as `LEN1` base-16 digits, followed by the checksum digits.
fn digits(digest: &Node) -> [usize; LEN] {
    let mut out = [0usize; LEN];

    // Two digits per byte, high nibble first.
    for (i, byte) in digest.iter().enumerate() {
        out[2 * i] = (byte >> LG_W) as usize;
        out[2 * i + 1] = (byte & (W as u8 - 1)) as usize;
    }

    // Checksum: how far each digit is from the top of its chain. Raising any
    // message digit lowers the checksum, so a forger cannot advance every
    // chain at once.
    let checksum: usize = out[..LEN1].iter().map(|digit| W - 1 - digit).sum();
    for (i, slot) in out[LEN1..].iter_mut().enumerate() {
        let shift = LG_W * (LEN - LEN1 - 1 - i);
        *slot = (checksum >> shift) & (W - 1);
    }
    out
}

/// The leaf public key for slot `leaf`, from that slot's seed.
pub fn public_key(pk_seed: &Node, leaf: u32, seed: &Seed) -> Node {
    let mut ends = [0u8; LEN * N];
    for i in 0..LEN {
        let secret = prf(pk_seed, &Adrs::wots_secret(leaf, i as u32), seed);
        let end = chain(pk_seed, leaf, i, 0, W - 1, secret);
        ends[i * N..(i + 1) * N].copy_from_slice(&end);
    }
    thash(pk_seed, &Adrs::wots_pk(leaf), &ends)
}

/// Signs a message digest with the key for slot `leaf`.
pub fn sign(pk_seed: &Node, leaf: u32, seed: &Seed, digest: &Node) -> Vec<Node> {
    digits(digest)
        .iter()
        .enumerate()
        .map(|(i, &digit)| {
            let secret = prf(pk_seed, &Adrs::wots_secret(leaf, i as u32), seed);
            chain(pk_seed, leaf, i, 0, digit, secret)
        })
        .collect()
}

/// Recomputes the leaf public key from a signature. It matches the real leaf
/// only if the signature is valid for `digest`.
pub fn public_key_from_signature(
    pk_seed: &Node,
    leaf: u32,
    signature: &[Node],
    digest: &Node,
) -> Node {
    debug_assert_eq!(signature.len(), LEN);

    let mut ends = [0u8; LEN * N];
    for (i, (&digit, value)) in digits(digest).iter().zip(signature).enumerate() {
        let end = chain(pk_seed, leaf, i, digit, W - 1 - digit, *value);
        ends[i * N..(i + 1) * N].copy_from_slice(&end);
    }
    thash(pk_seed, &Adrs::wots_pk(leaf), &ends)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digits_are_nibbles_then_checksum() {
        let mut digest = [0u8; N];
        digest[0] = 0xA5;
        let d = digits(&digest);

        assert_eq!(d[0], 0xA);
        assert_eq!(d[1], 0x5);
        assert!(d.iter().all(|&x| x < W));

        // All other message digits are 0, so each contributes W - 1 = 15.
        let expected = (LEN1 - 2) * (W - 1) + (W - 1 - 0xA) + (W - 1 - 0x5);
        let got = (d[LEN1] << 8) | (d[LEN1 + 1] << 4) | d[LEN1 + 2];
        assert_eq!(got, expected);
    }

    #[test]
    fn checksum_falls_when_a_digit_rises() {
        let low = digits(&[0x00; N]);
        let high = digits(&[0xFF; N]);
        let checksum = |d: &[usize; LEN]| (d[LEN1] << 8) | (d[LEN1 + 1] << 4) | d[LEN1 + 2];
        assert!(checksum(&low) > checksum(&high));
        assert_eq!(checksum(&high), 0);
    }
}
