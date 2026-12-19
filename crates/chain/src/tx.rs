//! Transactions: what a user can ask the chain to do.
//!
//! | Transaction        | Signed by                  | Does                              |
//! |--------------------|----------------------------|-----------------------------------|
//! | `Transfer`         | the sender's identity key  | moves coins                       |
//! | `Call`             | the caller's identity key  | calls a contract                     |
//! | `Deploy`           | the deployer's identity key | puts a RISC-V contract on the chain |
//! | `Leave`            | the sender's identity key  | gives up a seat at the next epoch start |
//! | `Announce`         | the account's identity key | rotates a vote key (`announce.rs`) |
//!
//! Dev notes:
//! - **Signed with a post-quantum scheme, always.** The signature travels as
//!   the wire format `[scheme id][public key][signature]`, so the address is
//!   recovered from the transaction itself. There is no separate "from" field
//!   that could disagree with the signature.
//! - **Replay protection is the `nonce`.** It must equal the sender's current
//!   transaction number (`Ledger::nonce`), and is used up when the
//!   transaction runs, even if the call itself then fails.
//! - **The signed bytes** are
//!   `"qwill/tx/v1" || network id || genesis id || nonce || body` (`ChainId`).
//!   That is why a transaction is valid on one chain only: not on the other
//!   network, and not on another chain of the same network, such as a
//!   testnet before a reset (QW-11). The signature simply does not check out.
//! - **Transactions decode** (`Tx::decode`), so a wallet can build and sign
//!   one on its own device and hand the node plain bytes. Decoding only
//!   parses; nothing is trusted until `SignedTx::sender` has checked the
//!   signature for the right chain.
//! - **Deploying is a transaction, for VM contracts only.** `Deploy` carries the
//!   compiled contract and the setup call, and runs the setup call right away; if
//!   the VM refuses the bytes or the setup fails, nothing is registered (see
//!   `contracts.rs`). Native contracts are compiled into the node, so only the node
//!   can add them.
//! - **Fees** (`fees.rs`): every transaction except `Leave` pays in the native coin. The
//!   most a transaction can cost is worked out from the transaction itself
//!   (`fees::cap`), and the sender must hold that much or it is
//!   refused before it uses its transaction number.

use crate::address::address_of_wire;
use crate::codec::{Put, Reader};
use crate::error::{Error, Result};
use crate::hash::{shake, Hash};
use crate::ledger::Coin;
use crate::network::ChainId;
use crate::settings::{TX_DOMAIN, TX_DOMAIN_V2, TX_ID_DOMAIN};
use qwill_contracts::{Address, Amount};
use qwill_crypto::{wire, Scheme, Signer};

/// What a signed transaction does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    /// Moves `amount` of `coin` (in its smallest unit) to `to`.
    Transfer {
        coin: Coin,
        to: Address,
        amount: Amount,
    },
    Call {
        contract: Address,
        gas_limit: u64,
        input: Vec<u8>,
    },
    /// Gives up the sender's seat at the next epoch start (see `seats.rs`).
    Leave,
    /// A call that carries coins: `value` moves from the sender to the contract
    /// before it runs (and back, if the call fails). A call without coins is
    /// always a plain `Call`, so every call has exactly one encoding.
    CallWith {
        contract: Address,
        gas_limit: u64,
        value: Vec<(Coin, Amount)>,
        input: Vec<u8>,
    },
    /// Puts a RISC-V contract on the chain. It lands at an address decided by the
    /// sender, `salt` and the code (`contract_address`), and `init` is its setup
    /// call. Change `salt` to deploy the same code again.
    Deploy {
        salt: u64,
        gas_limit: u64,
        code: Vec<u8>,
        init: Vec<u8>,
    },
    /// Proposes `code` as the chain's next runtime (seat holders only; see
    /// `runtime.rs`).
    ProposeRuntime { code: Vec<u8> },
    /// Approves the open runtime proposal whose code hash is `hash`.
    ApproveRuntime { hash: [u8; 32] },
}

impl Body {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Transfer { coin, to, amount } => Put::new()
                .byte(0)
                .byte(coin.id())
                .address(*to)
                .u128(*amount),
            Self::Call {
                contract,
                gas_limit,
                input,
            } => Put::new()
                .byte(1)
                .address(*contract)
                .u64(*gas_limit)
                .bytes(input),
            Self::Leave => Put::new().byte(2),
            Self::CallWith {
                contract,
                gas_limit,
                value,
                input,
            } => {
                let mut put = Put::new()
                    .byte(4)
                    .address(*contract)
                    .u64(*gas_limit)
                    .byte(value.len() as u8);
                for (coin, amount) in value {
                    put = put.byte(coin.id()).u128(*amount);
                }
                put.bytes(input)
            }
            Self::Deploy {
                salt,
                gas_limit,
                code,
                init,
            } => Put::new()
                .byte(3)
                .u64(*salt)
                .u64(*gas_limit)
                .bytes(code)
                .bytes(init),
            Self::ProposeRuntime { code } => Put::new().byte(5).bytes(code),
            Self::ApproveRuntime { hash } => Put::new().byte(6).raw(hash),
        }
        .finish()
    }

    /// The inverse of `encode`. Unknown kinds and coins are errors, never guesses.
    fn decode(reader: &mut Reader) -> Result<Self> {
        Ok(match reader.byte("transaction kind")? {
            0 => Self::Transfer {
                coin: Coin::from_id(reader.byte("coin")?).ok_or(Error::Malformed("coin"))?,
                to: reader.address("recipient")?,
                amount: reader.u128("amount")?,
            },
            1 => Self::Call {
                contract: reader.address("contract address")?,
                gas_limit: reader.u64("gas limit")?,
                input: reader.bytes("call input")?,
            },
            2 => Self::Leave,
            3 => Self::Deploy {
                salt: reader.u64("salt")?,
                gas_limit: reader.u64("gas limit")?,
                code: reader.bytes("contract code")?,
                init: reader.bytes("setup call")?,
            },
            4 => {
                let contract = reader.address("contract address")?;
                let gas_limit = reader.u64("gas limit")?;
                let count = usize::from(reader.byte("number of coins")?);
                if count == 0 || count > qwill_contracts::MAX_VALUE_ITEMS {
                    return Err(Error::Malformed("number of coins"));
                }
                let mut value: Vec<(Coin, Amount)> = Vec::with_capacity(count);
                for _ in 0..count {
                    let coin =
                        Coin::from_id(reader.byte("coin")?).ok_or(Error::Malformed("coin"))?;
                    // One entry per coin, in id order: one encoding per call.
                    if value.last().is_some_and(|(last, _)| last.id() >= coin.id()) {
                        return Err(Error::Malformed("coins out of order"));
                    }
                    value.push((coin, reader.u128("amount")?));
                }
                Self::CallWith {
                    contract,
                    gas_limit,
                    value,
                    input: reader.bytes("call input")?,
                }
            }
            5 => Self::ProposeRuntime {
                code: reader.bytes("runtime code")?,
            },
            6 => Self::ApproveRuntime {
                hash: reader.take_array::<32>("runtime hash")?,
            },
            _ => return Err(Error::Malformed("transaction kind")),
        })
    }

    /// The gas this transaction asks for (what counts against a block).
    pub fn gas_asked(&self) -> u64 {
        match self {
            Self::Call { gas_limit, .. }
            | Self::CallWith { gas_limit, .. }
            | Self::Deploy { gas_limit, .. } => (*gas_limit).min(crate::settings::MAX_TX_GAS),
            Self::Transfer { .. }
            | Self::Leave
            | Self::ProposeRuntime { .. }
            | Self::ApproveRuntime { .. } => 0,
        }
    }
}

/// What a transaction offers to pay per gas (`fees.rs`): at most
/// `max_fee_per_gas` in all, of which up to `tip_per_gas` above the base fee
/// goes to the proposer. Both are in smallest units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeeCaps {
    pub max_fee_per_gas: u128,
    pub tip_per_gas: u128,
}

impl FeeCaps {
    /// What a transaction signed without prices offers: the floor price
    /// (`BASE_FEE_FLOOR`) and no tip. It pays what it always did while the
    /// chain is quiet, and waits while the base fee is above the floor.
    pub const LEGACY: Self = Self {
        max_fee_per_gas: crate::settings::BASE_FEE_FLOOR,
        tip_per_gas: 0,
    };
}

/// A transaction signed by an account's identity key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedTx {
    pub nonce: u64,
    /// The prices it offers; `None` for a transaction signed without them
    /// (`FeeCaps::LEGACY`). They are signed (`"qwill/tx/v2"`), so nobody can
    /// raise them.
    pub fees: Option<FeeCaps>,
    pub body: Body,
    /// `[scheme id][public key][signature]`.
    pub wire: Vec<u8>,
}

impl SignedTx {
    /// Signs `body` with `identity`, without prices (`FeeCaps::LEGACY`).
    pub fn sign(
        chain: ChainId,
        scheme: &dyn Scheme,
        identity: &mut dyn Signer,
        nonce: u64,
        body: Body,
    ) -> Result<Self> {
        Self::sign_with(chain, scheme, identity, nonce, None, body)
    }

    /// Signs `body` with `identity`, offering `fees` (or none).
    pub fn sign_with(
        chain: ChainId,
        scheme: &dyn Scheme,
        identity: &mut dyn Signer,
        nonce: u64,
        fees: Option<FeeCaps>,
        body: Body,
    ) -> Result<Self> {
        let signature = identity.sign(&signed_bytes(chain, nonce, fees, &body))?;
        Ok(Self {
            nonce,
            fees,
            body,
            wire: wire::encode(scheme, &identity.public_key(), &signature),
        })
    }

    /// The prices it offers (`FeeCaps::LEGACY` when it names none).
    pub fn caps(&self) -> FeeCaps {
        self.fees.unwrap_or(FeeCaps::LEGACY)
    }

    /// Checks the signature, for `chain`, and returns who sent it. A
    /// transaction signed for another network or chain fails here.
    pub fn sender(&self, chain: ChainId) -> Result<Address> {
        let scheme = wire::verify(
            &signed_bytes(chain, self.nonce, self.fees, &self.body),
            &self.wire,
        )?;
        if !scheme.quantum_safe() {
            return Err(Error::WeakScheme(scheme.name()));
        }
        address_of_wire(&self.wire)
    }

    /// Without the tag: nonce, the prices if any, body, signature.
    fn encode(&self) -> Vec<u8> {
        let mut put = Put::new().u64(self.nonce);
        if let Some(fees) = self.fees {
            put = put.u128(fees.max_fee_per_gas).u128(fees.tip_per_gas);
        }
        put.raw(&self.body.encode()).bytes(&self.wire).finish()
    }

    fn decode(reader: &mut Reader, priced: bool) -> Result<Self> {
        let nonce = reader.u64("transaction number")?;
        let fees = if priced {
            let caps = FeeCaps {
                max_fee_per_gas: reader.u128("max fee per gas")?,
                tip_per_gas: reader.u128("tip per gas")?,
            };
            if caps.tip_per_gas > caps.max_fee_per_gas {
                return Err(Error::Malformed("a tip above the max fee"));
            }
            Some(caps)
        } else {
            None
        };
        Ok(Self {
            nonce,
            fees,
            body: Body::decode(reader)?,
            wire: reader.bytes("signature")?,
        })
    }
}

/// Anything that can sit in a block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tx {
    Signed(SignedTx),
    /// A rotation announcement; it carries its own signature.
    Announce(Vec<u8>),
    /// Proof that a seat voted for two blocks in one slot (`slashing.rs`);
    /// the two vote signatures are its proof.
    Evidence(crate::slashing::Evidence),
}

impl Tx {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Signed(tx) => Put::new()
                .byte(if tx.fees.is_some() { 3 } else { 0 })
                .raw(&tx.encode()),
            Self::Announce(bytes) => Put::new().byte(1).bytes(bytes),
            Self::Evidence(evidence) => evidence.write(Put::new().byte(2)),
        }
        .finish()
    }

    /// The transaction's id: a hash of its encoded bytes, so it names exactly
    /// these bytes (the signature included). Block explorers look
    /// transactions up by it. It is not the thing that is signed.
    pub fn id(&self) -> Hash {
        shake(TX_ID_DOMAIN, &[&self.encode()])
    }

    /// Reads one transaction from exactly `bytes` (the same bytes `encode`
    /// gives, which are also what a block carries). This only parses; the
    /// signature is checked by `SignedTx::sender`.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(bytes);
        let tx = match reader.byte("transaction tag")? {
            0 => Self::Signed(SignedTx::decode(&mut reader, false)?),
            3 => Self::Signed(SignedTx::decode(&mut reader, true)?),
            1 => Self::Announce(reader.bytes("announcement")?),
            2 => Self::Evidence(crate::slashing::Evidence::read(&mut reader)?),
            _ => return Err(Error::Malformed("transaction tag")),
        };
        reader.finish("transaction (extra bytes at the end)")?;
        Ok(tx)
    }
}

/// What is signed: `"qwill/tx/v1" || chain || nonce || body`, or with prices
/// `"qwill/tx/v2" || chain || nonce || max fee || tip || body`. The two
/// domains differ, so a signature for one form never checks as the other.
fn signed_bytes(chain: ChainId, nonce: u64, fees: Option<FeeCaps>, body: &Body) -> Vec<u8> {
    match fees {
        None => [
            TX_DOMAIN,
            &chain.to_bytes(),
            &nonce.to_le_bytes(),
            &body.encode(),
        ]
        .concat(),
        Some(fees) => [
            TX_DOMAIN_V2,
            &chain.to_bytes(),
            &nonce.to_le_bytes(),
            &fees.max_fee_per_gas.to_le_bytes(),
            &fees.tip_per_gas.to_le_bytes(),
            &body.encode(),
        ]
        .concat(),
    }
}
