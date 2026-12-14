//! Behaviour tests for forward-secure vote keys.

use qwill_votes::{
    signature_len, Error, FileStore, MemoryStore, PublicKey, SecretState, Signature, StateStore,
    VoteKey, N, PUBLIC_KEY_LEN, SECRET_STATE_LEN,
};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// 16 slots: enough to be interesting, small enough to be fast.
const HEIGHT: u8 = 4;
const SLOTS: u32 = 1 << HEIGHT;

fn new_key() -> (VoteKey<MemoryStore>, PublicKey) {
    VoteKey::generate(HEIGHT, MemoryStore::default()).expect("key generation")
}

fn temp_dir(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    std::env::temp_dir().join(format!("qwill-votes-{name}-{}-{nanos}", std::process::id()))
}

// ── Signing and verifying ───────────────────────────────────────────────
#[test]
fn every_slot_signs_and_verifies() {
    let (mut key, public) = new_key();

    for slot in 0..SLOTS {
        let msg = format!("vote for block {slot}");
        let signature = key.sign(slot, msg.as_bytes()).expect("sign");
        public
            .verify(slot, msg.as_bytes(), &signature)
            .unwrap_or_else(|e| panic!("slot {slot}: {e}"));
    }
    assert_eq!(key.remaining(), 0);
}

#[test]
fn wrong_message_slot_or_key_is_rejected() {
    let (mut key, public) = new_key();
    let (_, other_public) = new_key();
    let signature = key.sign(3, b"yes").expect("sign");

    assert!(public.verify(3, b"yes", &signature).is_ok());
    assert!(matches!(
        public.verify(3, b"no", &signature),
        Err(Error::BadSignature)
    ));
    assert!(matches!(
        public.verify(4, b"yes", &signature),
        Err(Error::WrongSlot {
            expected: 4,
            got: 3
        })
    ));
    assert!(matches!(
        other_public.verify(3, b"yes", &signature),
        Err(Error::BadSignature)
    ));
}

#[test]
fn every_flipped_bit_is_rejected() {
    let (mut key, public) = new_key();
    let signature = key.sign(5, b"yes").expect("sign");
    let bytes = signature.to_bytes();

    // Flip one bit in each byte in turn: slot, WOTS+ values, Merkle path.
    for i in 0..bytes.len() {
        let mut bad = bytes.clone();
        bad[i] ^= 0x01;
        let forged = Signature::from_bytes(&bad, HEIGHT).expect("same length");
        assert!(
            public.verify(5, b"yes", &forged).is_err(),
            "flipping a bit of byte {i} was accepted"
        );
    }
}

// ── One signature per slot ──────────────────────────────────────────────
#[test]
fn slots_cannot_be_reused_or_revisited() {
    let (mut key, public) = new_key();

    let first = key.sign(3, b"first").expect("sign");
    assert!(matches!(
        key.sign(3, b"conflicting"),
        Err(Error::SlotAlreadyUsed {
            requested: 3,
            next: 4
        })
    ));
    assert!(matches!(
        key.sign(1, b"earlier"),
        Err(Error::SlotAlreadyUsed { .. })
    ));

    // Skipping ahead is allowed and the skipped slots are gone for good.
    let later = key.sign(9, b"later").expect("sign");
    assert_eq!(key.next_slot(), 10);
    assert!(matches!(
        key.sign(5, b"skipped"),
        Err(Error::SlotAlreadyUsed { .. })
    ));

    assert!(public.verify(3, b"first", &first).is_ok());
    assert!(public.verify(9, b"later", &later).is_ok());
}

#[test]
fn slots_beyond_capacity_are_rejected() {
    let (mut key, _) = new_key();
    assert!(matches!(
        key.sign(SLOTS, b"too far"),
        Err(Error::SlotOutOfRange {
            slot: 16,
            capacity: 16
        })
    ));
    assert_eq!(
        key.next_slot(),
        0,
        "a rejected request must not use up slots"
    );
}

// ── Encodings ───────────────────────────────────────────────────────────
#[test]
fn encodings_have_documented_sizes_and_roundtrip() {
    let (mut key, public) = new_key();
    let signature = key.sign(2, b"msg").expect("sign");

    assert_eq!(public.to_bytes().len(), PUBLIC_KEY_LEN);
    assert_eq!(PUBLIC_KEY_LEN, 1 + 2 * N);
    assert_eq!(
        PublicKey::from_bytes(&public.to_bytes()).expect("pk"),
        public
    );

    let bytes = signature.to_bytes();
    assert_eq!(bytes.len(), signature_len(HEIGHT));
    assert_eq!(
        Signature::from_bytes(&bytes, HEIGHT).expect("sig"),
        signature
    );

    assert!(Signature::from_bytes(&bytes[1..], HEIGHT).is_err());
    assert!(Signature::from_bytes(&bytes, HEIGHT + 1).is_err());
    assert!(PublicKey::from_bytes(&public.to_bytes()[1..]).is_err());
}

#[test]
fn invalid_heights_are_rejected() {
    for height in [0, qwill_votes::MAX_HEIGHT + 1] {
        let result = VoteKey::generate(height, MemoryStore::default());
        assert!(matches!(result, Err(Error::InvalidHeight(h)) if h == height));
    }
}

// ── Forward security ────────────────────────────────────────────────────
/// An attacker who steals the key's state after slot 5 holds the seed for
/// slot 6 onward. Pretending the state is older must not let them sign for
/// slot 5, because the seed cannot be run backwards.
#[test]
fn rewinding_a_stolen_state_does_not_enable_forgery() {
    let (mut key, _) = new_key();
    for slot in 0..=5 {
        key.sign(slot, b"honest vote").expect("sign");
    }

    let material = key.store().public.clone().expect("public material");
    let stolen = key.store().secret.clone().expect("secret state");
    assert_eq!(stolen.next_slot(), 6);

    // Control: the genuine state is accepted.
    assert!(VoteKey::resume(material.clone(), stolen.clone(), MemoryStore::default()).is_ok());

    // Attack: claim the stolen seed belongs to slot 5.
    let rewound = SecretState::from_parts(5, *stolen.seed());
    let attempt = VoteKey::resume(material, rewound, MemoryStore::default());
    assert!(matches!(attempt, Err(Error::StateMismatch)));
}

// ── Persistence ─────────────────────────────────────────────────────────
#[test]
fn file_store_survives_restart_and_keeps_slots_used() {
    let dir = temp_dir("restart");
    let (mut key, public) =
        VoteKey::generate(HEIGHT, FileStore::new(&dir).expect("dir")).expect("keygen");

    let before = key.sign(0, b"before restart").expect("sign");
    key.sign(1, b"also before").expect("sign");
    key.sign(2, b"still before").expect("sign");
    drop(key); // the process "restarts"

    let store = FileStore::new(&dir).expect("dir");
    let (material, secret) = store.load().expect("load saved key");
    assert_eq!(secret.next_slot(), 3);
    let mut key = VoteKey::resume(material, secret, store).expect("resume");

    assert!(matches!(
        key.sign(2, b"replay after restart"),
        Err(Error::SlotAlreadyUsed { .. })
    ));
    let after = key.sign(3, b"after restart").expect("sign");

    assert!(public.verify(0, b"before restart", &before).is_ok());
    assert!(public.verify(3, b"after restart", &after).is_ok());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("secret.bin"))
            .expect("secret file")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "secret state must be owner-only");
    }
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

/// A store that can be told to fail its next secret save.
struct FlakyStore {
    inner: MemoryStore,
    fail_next: Arc<AtomicBool>,
}

impl StateStore for FlakyStore {
    fn save_public(&mut self, material: &qwill_votes::PublicMaterial) -> io::Result<()> {
        self.inner.save_public(material)
    }

    fn save_secret(&mut self, secret: &SecretState) -> io::Result<()> {
        if self.fail_next.swap(false, Ordering::SeqCst) {
            return Err(io::Error::other("disk full"));
        }
        self.inner.save_secret(secret)
    }
}

#[test]
fn failed_save_releases_no_signature_and_leaves_the_slot_open() {
    let fail_next = Arc::new(AtomicBool::new(false));
    let store = FlakyStore {
        inner: MemoryStore::default(),
        fail_next: Arc::clone(&fail_next),
    };
    let (mut key, public) = VoteKey::generate(HEIGHT, store).expect("keygen");

    fail_next.store(true, Ordering::SeqCst);
    assert!(matches!(key.sign(2, b"vote"), Err(Error::Persist(_))));
    assert_eq!(
        key.next_slot(),
        0,
        "state must not advance on a failed save"
    );

    // Nothing was released, so signing the same slot again is safe.
    let signature = key.sign(2, b"vote").expect("retry");
    assert!(public.verify(2, b"vote", &signature).is_ok());
}

#[test]
fn corrupted_state_is_detected_on_resume() {
    let (mut key, _) = new_key();
    key.sign(0, b"vote").expect("sign");
    let material = key.store().public.clone().expect("public material");
    let secret = key.store().secret.clone().expect("secret state");

    // A flipped bit in the seed.
    let mut bytes = secret.to_bytes();
    bytes[10] ^= 0x01;
    let corrupted = SecretState::from_bytes(&bytes).expect("still well-formed");
    assert!(matches!(
        VoteKey::resume(material.clone(), corrupted, MemoryStore::default()),
        Err(Error::StateMismatch)
    ));

    // A state that claims more slots than the key has.
    let impossible = SecretState::from_parts(SLOTS + 1, *secret.seed());
    assert!(matches!(
        VoteKey::resume(material, impossible, MemoryStore::default()),
        Err(Error::StateMismatch)
    ));

    // Wrong length or version.
    assert!(SecretState::from_bytes(&bytes[1..]).is_err());
    assert_eq!(bytes.len(), SECRET_STATE_LEN);
}
