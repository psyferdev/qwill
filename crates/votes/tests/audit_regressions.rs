//! Regression tests for the December 2026 security review (QW-04, QW-21).

use qwill_votes::{Error, FileStore, MemoryStore, VoteKey};
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_dir(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("qwill-audit-{name}-{}-{nanos}", std::process::id()))
}

#[test]
fn qw04_a_restored_backup_cannot_sign_a_slot_the_chain_has_passed() {
    let dir = temp_dir("restore");
    let (mut key, public) =
        VoteKey::generate(5, FileStore::with_machine_id(&dir, b"host-a").unwrap()).unwrap();
    let backup = fs::read(dir.join("secret.bin")).unwrap();
    key.sign(3, b"block A").unwrap();
    drop(key);

    // The backup comes back. It is internally valid, so it loads...
    fs::write(dir.join("secret.bin"), &backup).unwrap();
    let store = FileStore::with_machine_id(&dir, b"host-a").unwrap();
    let (material, secret) = store.load().unwrap();
    let mut key = VoteKey::resume(material, secret, store).unwrap();
    // ...but the node moves it to the chain's slot before signing anything.
    key.advance_to(4).unwrap();
    assert!(matches!(
        key.sign(3, b"block B"),
        Err(Error::SlotAlreadyUsed {
            requested: 3,
            next: 4
        })
    ));
    // And the move is saved: a restart does not undo it.
    drop(key);
    let store = FileStore::with_machine_id(&dir, b"host-a").unwrap();
    let (material, secret) = store.load().unwrap();
    let mut key = VoteKey::resume(material, secret, store).unwrap();
    assert_eq!(key.next_slot(), 4);
    let sig = key.sign(4, b"block C").unwrap();
    public.verify(4, b"block C", &sig).unwrap();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn qw04_a_key_copied_to_another_machine_refuses_to_load() {
    let dir = temp_dir("copied");
    VoteKey::generate(4, FileStore::with_machine_id(&dir, b"host-a").unwrap()).unwrap();
    let elsewhere = FileStore::with_machine_id(&dir, b"host-b").unwrap();
    assert!(matches!(elsewhere.load(), Err(Error::KeyMoved)));
    assert!(FileStore::with_machine_id(&dir, b"host-a")
        .unwrap()
        .load()
        .is_ok());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn qw04_a_key_saved_before_machine_binding_is_adopted_once() {
    let dir = temp_dir("legacy");
    VoteKey::generate(4, FileStore::with_machine_id(&dir, b"host-a").unwrap()).unwrap();
    fs::remove_file(dir.join("host.id")).unwrap();
    // First load on a machine ties it there; another machine is then refused.
    assert!(FileStore::with_machine_id(&dir, b"host-a")
        .unwrap()
        .load()
        .is_ok());
    assert!(matches!(
        FileStore::with_machine_id(&dir, b"host-b").unwrap().load(),
        Err(Error::KeyMoved)
    ));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn qw21_silent_slots_are_gone_once_the_key_moves_past_them() {
    let (mut key, _) = VoteKey::generate(5, MemoryStore::default()).unwrap();
    key.sign(0, b"slot 0").unwrap();
    // Silent from slot 1 to 11; the validator still advances every slot.
    key.advance_to(12).unwrap();
    // A thief takes the saved state now.
    let store = key.store();
    let material = store.public.clone().unwrap();
    let stolen = store.secret.clone().unwrap();
    let mut thief = VoteKey::resume(material, stolen, MemoryStore::default()).unwrap();
    for past in 1..12 {
        assert!(matches!(
            thief.sign(past, b"rewrite"),
            Err(Error::SlotAlreadyUsed { .. })
        ));
    }
    assert!(thief.sign(12, b"now").is_ok());
}

#[test]
fn qw21_advance_to_never_moves_back_and_stops_at_the_end() {
    let (mut key, _) = VoteKey::generate(3, MemoryStore::default()).unwrap();
    key.advance_to(5).unwrap();
    key.advance_to(2).unwrap();
    assert_eq!(key.next_slot(), 5);
    key.advance_to(u32::MAX).unwrap();
    assert_eq!(key.remaining(), 0);
    assert!(key.sign(7, b"x").is_err());
    // A state at the very end still resumes.
    let store = key.store();
    let resumed = VoteKey::resume(
        store.public.clone().unwrap(),
        store.secret.clone().unwrap(),
        MemoryStore::default(),
    );
    assert!(resumed.is_ok());
}
