//! Tests for the caching, parallel verification engine.

use qwill_crypto::schemes::ids;
use qwill_crypto::{wire, Config, Error, Scheme, SignedTx, Signer, Stats, Verifier, SCHEMES};

/// Schemes quick enough to sign with in tests (SLH-DSA signing is slow).
fn fast_schemes() -> impl Iterator<Item = &'static dyn Scheme> {
    SCHEMES.iter().copied().filter(|s| s.id() != ids::SLH_DSA)
}

fn make_tx(scheme: &dyn Scheme, signer: &mut dyn Signer, msg: &[u8]) -> SignedTx {
    let sig = signer.sign(msg).expect("sign");
    SignedTx {
        msg: msg.to_vec(),
        wire: wire::encode(scheme, &signer.public_key(), &sig),
    }
}

/// Flips one bit of the message, invalidating the signature.
fn tamper(tx: &mut SignedTx) {
    tx.msg[0] ^= 0x01;
}

#[test]
fn batch_results_match_single_verification() {
    for scheme in fast_schemes() {
        let mut signer = scheme.generate().expect("keygen");
        let mut txs: Vec<SignedTx> = (0..8u8)
            .map(|i| make_tx(scheme, signer.as_mut(), &[i, 1, 2, 3]))
            .collect();
        for tx in txs.iter_mut().skip(1).step_by(2) {
            tamper(tx); // odd positions become invalid
        }

        let verifier = Verifier::new(Config::default());
        let batch = verifier.verify_batch(&txs);

        for (i, (tx, result)) in txs.iter().zip(&batch).enumerate() {
            let expected = wire::verify(&tx.msg, &tx.wire).map(|_| ());
            assert_eq!(*result, expected, "{} tx {i}", scheme.name());
            assert_eq!(result.is_ok(), i % 2 == 0, "{} tx {i}", scheme.name());
        }
    }
}

#[test]
fn verified_cache_skips_repeat_work() {
    for scheme in fast_schemes() {
        let mut signer = scheme.generate().expect("keygen");
        let tx = make_tx(scheme, signer.as_mut(), b"pay bob");

        let verifier = Verifier::new(Config::default());
        assert_eq!(verifier.verify(&tx.msg, &tx.wire), Ok(()));
        assert_eq!(verifier.verify(&tx.msg, &tx.wire), Ok(()));

        let expected = Stats {
            skipped_verifications: 1,
            key_cache_hits: 0,
            key_decodes: 1,
            signature_checks: 1,
        };
        assert_eq!(verifier.stats(), expected, "{}", scheme.name());
    }
}

#[test]
fn key_cache_decodes_each_account_once() {
    let config = Config {
        key_cache_size: 16,
        verified_cache_size: 0, // isolate the key cache
    };

    for scheme in fast_schemes() {
        let mut signer = scheme.generate().expect("keygen");
        let verifier = Verifier::new(config);

        for i in 0..5u8 {
            let tx = make_tx(scheme, signer.as_mut(), &[i]);
            assert_eq!(verifier.verify(&tx.msg, &tx.wire), Ok(()));
        }

        let expected = Stats {
            skipped_verifications: 0,
            key_cache_hits: 4,
            key_decodes: 1,
            signature_checks: 5,
        };
        assert_eq!(verifier.stats(), expected, "{}", scheme.name());
    }
}

#[test]
fn failures_are_never_cached() {
    for scheme in fast_schemes() {
        let mut signer = scheme.generate().expect("keygen");
        let mut tx = make_tx(scheme, signer.as_mut(), b"pay bob");
        tamper(&mut tx);

        let verifier = Verifier::new(Config::default());
        for _ in 0..2 {
            assert_eq!(
                verifier.verify(&tx.msg, &tx.wire),
                Err(Error::BadSignature),
                "{}",
                scheme.name()
            );
        }

        let stats = verifier.stats();
        assert_eq!(stats.skipped_verifications, 0, "{}", scheme.name());
        assert_eq!(stats.signature_checks, 2, "{}", scheme.name());
    }
}

/// A cached success must not vouch for the same signature on a different message.
#[test]
fn cache_hit_requires_identical_message() {
    for scheme in fast_schemes() {
        let mut signer = scheme.generate().expect("keygen");
        let tx = make_tx(scheme, signer.as_mut(), b"pay bob 5");

        let verifier = Verifier::new(Config::default());
        assert_eq!(verifier.verify(&tx.msg, &tx.wire), Ok(()));
        assert_eq!(
            verifier.verify(b"pay bob 500", &tx.wire),
            Err(Error::BadSignature),
            "{}",
            scheme.name()
        );
    }
}

#[test]
fn malformed_wire_is_rejected_without_panicking() {
    let verifier = Verifier::new(Config::default());
    assert!(matches!(
        verifier.verify(b"msg", &[]),
        Err(Error::BadLength { .. })
    ));
    assert!(matches!(
        verifier.verify(b"msg", &[250, 1, 2, 3]),
        Err(Error::UnknownScheme(250))
    ));
}
