//! Addresses: who an account is, and where a contract lives.
//!
//! The pinned values at the bottom are regression guards. If one of them
//! changes, every account and contract on every chain gets a new address:
//! that is a breaking change, so change it on purpose or not at all.

use qwill_chain::{
    address_of, address_of_wire, contract_address, native_code_hash, program_code_hash, Error,
};
use qwill_contracts::Address;
use qwill_crypto::schemes::ml_dsa::DEFAULT_BACKEND;
use qwill_crypto::wire;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn the_same_key_always_gives_the_same_address() {
    let a = address_of(1, b"public key bytes");
    let b = address_of(1, b"public key bytes");
    assert_eq!(a, b);
}

#[test]
fn the_scheme_is_part_of_the_address() {
    // The same bytes under two schemes are two different accounts.
    assert_ne!(address_of(1, b"key"), address_of(2, b"key"));
}

#[test]
fn different_keys_give_different_addresses() {
    assert_ne!(address_of(1, b"key a"), address_of(1, b"key b"));
}

#[test]
fn the_wire_form_gives_the_signers_address() {
    let mut signer = DEFAULT_BACKEND.generate_from_seed(&[7; 32]).unwrap();
    let signature = signer.sign(b"hello").unwrap();
    let bytes = wire::encode(DEFAULT_BACKEND, &signer.public_key(), &signature);
    assert_eq!(
        address_of_wire(&bytes).unwrap(),
        address_of(DEFAULT_BACKEND.id(), &signer.public_key())
    );
}

#[test]
fn garbage_has_no_address() {
    assert!(matches!(address_of_wire(&[]), Err(Error::Crypto(_))));
}

#[test]
fn a_contract_address_depends_on_deployer_salt_and_code() {
    let deployer = Address([1; 20]);
    let code = native_code_hash("managed_token");
    let base = contract_address(deployer, 0, &code);

    assert_eq!(base, contract_address(deployer, 0, &code));
    assert_ne!(base, contract_address(Address([2; 20]), 0, &code));
    assert_ne!(base, contract_address(deployer, 1, &code));
    assert_ne!(
        base,
        contract_address(deployer, 0, &native_code_hash("other"))
    );
}

#[test]
fn native_and_vm_code_never_share_a_hash() {
    // Same bytes, different kind of code: different identity.
    assert_ne!(native_code_hash("x"), program_code_hash(b"x"));
}

#[test]
fn a_seed_always_makes_the_same_account() {
    let make = || {
        let signer = DEFAULT_BACKEND.generate_from_seed(&[42; 32]).unwrap();
        address_of(DEFAULT_BACKEND.id(), &signer.public_key())
    };
    assert_eq!(make(), make());
}

// ── Pinned values ───────────────────────────────────────────────────────
// These were produced by this code, so they guard against ACCIDENTAL change;
// they are not an independent check that the construction is right.
#[test]
fn pinned_addresses() {
    let account = address_of(1, b"qwill");
    let contract = contract_address(Address([0xAB; 20]), 7, &native_code_hash("managed_token"));
    assert_eq!(hex(&account.0), "041f20c2e6e22d3cb5c9505eabd3e792ab2dc3f5");
    assert_eq!(hex(&contract.0), "dc5e4c437ea03197022b9ff5328d0d8ed71e9d6e");
    assert_eq!(
        hex(&native_code_hash("managed_token")),
        "006a609b951eb068722859124f0f4c0f8fbe2263dd97362aeddbae962e71be8e"
    );
    assert_eq!(
        hex(&program_code_hash(b"\x7fELF")),
        "0c6d10c27382625651ab8d3c418eae7cd033b8cd02962d2884b8469fba6ab972"
    );
}
