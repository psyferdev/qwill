//! Addresses: who an account is, derived from its post-quantum public key.
//!
//! ```text
//! account address = first 20 bytes of SHAKE256( "qwill/address/v0", scheme id, public key )
//! contract address   = first 20 bytes of SHAKE256( "qwill/contract/v0", deployer, salt, code hash )
//! ```
//!
//! Dev notes:
//! - **The scheme id is part of the hash.** The same bytes under two schemes
//!   are two different accounts. That also means switching an account to a
//!   new signature scheme is a new address, which is the safe default.
//! - **No one chooses an account address.** It is a hash of a key you hold, so
//!   only the holder of the matching secret key can sign for it.
//! - **Contract addresses are CREATE2-style**: deployer + salt + code. No account
//!   nonce is needed, and the same triple can only be deployed once. Change the
//!   salt to deploy the same code again.
//! - **How strong is 20 bytes?** An attacker needs a second key hashing to the
//!   same address: about 2^160 tries classically, 2^80 with Grover's search
//!   on a quantum computer. That is below the 128-bit target of the signature
//!   schemes. If you want full margin, set `ADDRESS_LEN` to 32 in
//!   `qwill-contracts/src/types.rs` (it costs 12 bytes per address on the wire).

use crate::error::Result;
use crate::hash::{shake, Hash};
use crate::settings::{ADDRESS_DOMAIN, CODE_DOMAIN, CONTRACT_DOMAIN};
use qwill_contracts::{Address, ADDRESS_LEN};
use qwill_crypto::wire;

/// The address of the account that owns `public_key` under scheme `scheme_id`.
pub fn address_of(scheme_id: u8, public_key: &[u8]) -> Address {
    Address(shake::<ADDRESS_LEN>(
        ADDRESS_DOMAIN,
        &[&[scheme_id], public_key],
    ))
}

/// The address behind a wire-format signature (`[scheme id][public key][signature]`).
/// Does not check the signature; verify it first.
pub fn address_of_wire(wire_bytes: &[u8]) -> Result<Address> {
    let (scheme, public_key, _signature) = wire::parse(wire_bytes)?;
    Ok(address_of(scheme.id(), public_key))
}

/// Where a contract lives: a hash of who deployed it, the salt they chose, and
/// the hash of its code.
pub fn contract_address(deployer: Address, salt: u64, code_hash: &Hash) -> Address {
    Address(shake::<ADDRESS_LEN>(
        CONTRACT_DOMAIN,
        &[&deployer.0, &salt.to_le_bytes(), code_hash],
    ))
}

/// The id of a RISC-V contract's code: a hash of its ELF bytes.
pub fn program_code_hash(elf: &[u8]) -> Hash {
    shake(CODE_DOMAIN, &[b"rv64im", elf])
}

/// The id of a contract that is compiled into the node, by its name.
pub fn native_code_hash(name: &str) -> Hash {
    shake(CODE_DOMAIN, &[b"native", name.as_bytes()])
}
