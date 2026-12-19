//! The two ML-DSA-44 backends must agree on every signature, valid or not.
//! Nodes on x86 verify with libcrux's AVX2 code and nodes on ARM with its
//! portable code; if they ever disagree on one signature, the network splits.
//! Here libcrux (AVX2 where the CPU has it) is checked against the pure-Rust
//! fips204 crate, an independent implementation, on valid signatures and on
//! thousands of corrupted ones (QW-38). CI should also run this on an ARM
//! machine, so libcrux's portable path is covered the same way.

use qwill_crypto::schemes::ml_dsa::{MlDsaFips204, MlDsaLibcrux};
use qwill_crypto::Scheme;

/// A small deterministic PRNG, so a failure can be reproduced.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 11
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Whether each backend accepts (`pk`, `message`, `signature`).
fn verdicts(pk: &[u8], message: &[u8], signature: &[u8]) -> (bool, bool) {
    let check = |scheme: &dyn Scheme| {
        scheme
            .prepare(pk)
            .and_then(|key| key.verify(message, signature))
            .is_ok()
    };
    (check(&MlDsaLibcrux), check(&MlDsaFips204))
}

/// One way to damage a byte string.
fn corrupt(rng: &mut Lcg, bytes: &mut [u8]) {
    let at = rng.below(bytes.len());
    match rng.below(4) {
        0 => bytes[at] ^= 1 << rng.below(8),
        1 => bytes[at] = rng.next() as u8,
        2 => bytes[at] = 0xff,
        _ => {
            // A run of zeros, which reaches the hint and norm checks.
            let end = (at + 1 + rng.below(32)).min(bytes.len());
            bytes[at..end].fill(0);
        }
    }
}

#[test]
fn both_backends_agree_on_valid_and_corrupted_signatures() {
    let mut rng = Lcg(0x5eed_0001);
    let mut checked = 0;
    for round in 0..8 {
        // Keys and signatures from both backends.
        let signer_scheme: &dyn Scheme = if round % 2 == 0 {
            &MlDsaLibcrux
        } else {
            &MlDsaFips204
        };
        let mut signer = signer_scheme.generate().unwrap();
        let pk = signer.public_key();
        let message = format!("differential round {round}").into_bytes();
        let signature = signer.sign(&message).unwrap();
        assert_eq!(verdicts(&pk, &message, &signature), (true, true));

        for _ in 0..300 {
            let mut bad = signature.clone();
            for _ in 0..1 + rng.below(3) {
                corrupt(&mut rng, &mut bad);
            }
            let (a, b) = verdicts(&pk, &message, &bad);
            assert_eq!(
                a, b,
                "signature disagreement, round {round}: libcrux {a}, fips204 {b}"
            );
            checked += 1;
        }
        for _ in 0..60 {
            let mut bad_pk = pk.clone();
            corrupt(&mut rng, &mut bad_pk);
            let (a, b) = verdicts(&bad_pk, &message, &signature);
            assert_eq!(
                a, b,
                "public key disagreement, round {round}: libcrux {a}, fips204 {b}"
            );
            checked += 1;
        }
    }
    assert_eq!(checked, 8 * 360);
}

#[test]
fn deterministic_signing_is_repeatable_and_the_same_in_both_backends() {
    use qwill_crypto::schemes::ml_dsa::{MlDsaFips204, MlDsaLibcrux};
    use qwill_crypto::Scheme;
    for seed in [[0u8; 32], [7; 32], [255; 32]] {
        let mut libcrux = MlDsaLibcrux
            .generate_deterministic_from_seed(&seed)
            .unwrap();
        let mut fips = MlDsaFips204
            .generate_deterministic_from_seed(&seed)
            .unwrap();
        assert_eq!(libcrux.public_key(), fips.public_key());
        for message in [&b""[..], b"qwill", &[9u8; 1000][..]] {
            let a = libcrux.sign(message).unwrap();
            assert_eq!(a, libcrux.sign(message).unwrap(), "the same every time");
            assert_eq!(a, fips.sign(message).unwrap(), "both backends agree");
            MlDsaFips204
                .verify(&libcrux.public_key(), message, &a)
                .unwrap();
            MlDsaLibcrux
                .verify(&fips.public_key(), message, &a)
                .unwrap();
        }
    }
    // The ordinary keys stay hedged: two signatures of one message differ.
    let mut hedged = MlDsaLibcrux.generate_from_seed(&[7; 32]).unwrap();
    assert_ne!(
        hedged.sign(b"qwill").unwrap(),
        hedged.sign(b"qwill").unwrap()
    );
}
