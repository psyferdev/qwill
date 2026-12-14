//! Checks that apply to every registered scheme. Add a scheme to
//! `qwill_crypto::SCHEMES` and it is covered here automatically.

use qwill_crypto::schemes::ed25519::Ed25519;
use qwill_crypto::schemes::ml_dsa::{MlDsaFips204, MlDsaLibcrux};
use qwill_crypto::{scheme_by_id, wire, Error, Scheme, SCHEMES};

const MSG: &[u8] = b"transfer 5 coins to alice";

/// Generates a keypair and signs `MSG`; returns `(public key, signature)`.
fn sign_msg(scheme: &dyn Scheme) -> (Vec<u8>, Vec<u8>) {
    let mut signer = scheme.generate().expect("keygen");
    let sig = signer.sign(MSG).expect("sign");
    (signer.public_key(), sig)
}

#[test]
fn sizes_match_declared_lengths() {
    for scheme in SCHEMES {
        let (pk, sig) = sign_msg(*scheme);
        assert_eq!(pk.len(), scheme.pk_len(), "{} pk", scheme.name());
        assert_eq!(sig.len(), scheme.sig_len(), "{} sig", scheme.name());
    }
}

#[test]
fn valid_signature_verifies() {
    for scheme in SCHEMES {
        let (pk, sig) = sign_msg(*scheme);
        assert_eq!(scheme.verify(&pk, MSG, &sig), Ok(()), "{}", scheme.name());
    }
}

#[test]
fn tampered_message_is_rejected() {
    for scheme in SCHEMES {
        let (pk, sig) = sign_msg(*scheme);
        let result = scheme.verify(&pk, b"transfer 500 coins to mallory", &sig);
        assert_eq!(result, Err(Error::BadSignature), "{}", scheme.name());
    }
}

#[test]
fn tampered_signature_is_rejected() {
    for scheme in SCHEMES {
        let (pk, mut sig) = sign_msg(*scheme);
        let middle = sig.len() / 2;
        sig[middle] ^= 0x01;
        assert!(scheme.verify(&pk, MSG, &sig).is_err(), "{}", scheme.name());
    }
}

#[test]
fn signature_from_another_key_is_rejected() {
    for scheme in SCHEMES {
        let (_, sig) = sign_msg(*scheme);
        let (other_pk, _) = sign_msg(*scheme);
        assert!(
            scheme.verify(&other_pk, MSG, &sig).is_err(),
            "{}",
            scheme.name()
        );
    }
}

#[test]
fn wrong_lengths_are_rejected() {
    for scheme in SCHEMES {
        let (pk, sig) = sign_msg(*scheme);
        let short_sig = &sig[..sig.len() - 1];
        let short_pk = &pk[..pk.len() - 1];
        assert!(matches!(
            scheme.verify(&pk, MSG, short_sig),
            Err(Error::BadLength { .. })
        ));
        assert!(matches!(
            scheme.verify(short_pk, MSG, &sig),
            Err(Error::BadLength { .. })
        ));
    }
}

#[test]
fn wire_format_roundtrips_at_declared_overhead() {
    for scheme in SCHEMES {
        let (pk, sig) = sign_msg(*scheme);
        let tx = wire::encode(*scheme, &pk, &sig);

        assert_eq!(tx.len(), scheme.reveal_overhead(), "{}", scheme.name());
        let signed_by = wire::verify(MSG, &tx).expect("verify");
        assert_eq!(signed_by.id(), scheme.id());
    }
}

#[test]
fn wire_rejects_unknown_scheme_and_truncation() {
    assert!(matches!(
        wire::verify(MSG, &[]),
        Err(Error::BadLength { .. })
    ));
    assert!(matches!(
        wire::verify(MSG, &[255, 0, 0]),
        Err(Error::UnknownScheme(255))
    ));

    let scheme = SCHEMES[0];
    let (pk, sig) = sign_msg(scheme);
    let mut tx = wire::encode(scheme, &pk, &sig);
    tx.pop();
    assert!(matches!(
        wire::verify(MSG, &tx),
        Err(Error::BadLength { .. })
    ));
}

/// Both ML-DSA backends implement FIPS 204, so each must accept the other's
/// signatures and public keys.
#[test]
fn ml_dsa_backends_interoperate() {
    let backends: [&dyn Scheme; 2] = [&MlDsaFips204, &MlDsaLibcrux];

    for signing_backend in backends {
        let (pk, sig) = sign_msg(signing_backend);
        for verifying_backend in backends {
            assert_eq!(
                verifying_backend.verify(&pk, MSG, &sig),
                Ok(()),
                "signed by {}, verified by {}",
                signing_backend.name(),
                verifying_backend.name()
            );
        }
    }
}

#[test]
fn scheme_ids_are_unique_and_resolvable() {
    for scheme in SCHEMES {
        let found = scheme_by_id(scheme.id()).expect("registered");
        assert_eq!(found.name(), scheme.name());
    }
    let mut ids: Vec<u8> = SCHEMES.iter().map(|s| s.id()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), SCHEMES.len(), "duplicate scheme id");
}

#[test]
fn ml_dsa_seed_keys_are_the_same_in_both_backends() {
    // The same seed must give the same key everywhere: that is what lets a
    // key be stored as its seed, and what FIPS 204 promises.
    let seed = [7u8; 32];
    let mut a = MlDsaFips204.generate_from_seed(&seed).unwrap();
    let mut b = MlDsaLibcrux.generate_from_seed(&seed).unwrap();
    assert_eq!(a.public_key(), b.public_key());

    // And a different seed gives a different key.
    let other = MlDsaLibcrux.generate_from_seed(&[8u8; 32]).unwrap();
    assert_ne!(a.public_key(), other.public_key());

    // A signature from the seed-derived key verifies.
    let sig = b.sign(b"hello").unwrap();
    MlDsaFips204
        .verify(&a.public_key(), b"hello", &sig)
        .unwrap();
    let sig = a.sign(b"hello").unwrap();
    MlDsaLibcrux
        .verify(&b.public_key(), b"hello", &sig)
        .unwrap();
}

#[test]
fn schemes_without_seed_keys_say_so() {
    assert!(Ed25519.generate_from_seed(&[0; 32]).is_err());
}
