//! A wallet: an account that is not a validator.
//!
//! It is only an identity key. It can hold coins and tokens and sign
//! transactions, and it has no vote key, so it never votes or earns rewards.
//!
//! Dev notes:
//! - Wallets exist so people using the front end can have an account of their
//!   own. The devnet holds the key and signs for you when you press "Send".
//!   A real wallet keeps the key on your own device; this is a devnet shortcut.
//! - **The key comes from the name** (like the validators'), so anyone who
//!   knows the name can sign as that wallet. Never put value behind a devnet
//!   wallet.

use crate::address::address_of;
use crate::announce;
use crate::error::Result;
use crate::network::ChainId;
use crate::tx::{Body, SignedTx};
use qwill_contracts::Address;
use qwill_crypto::schemes::ml_dsa::DEFAULT_BACKEND;
use qwill_crypto::Signer;
use qwill_votes::PublicKey;

pub struct Wallet {
    pub name: String,
    pub address: Address,
    identity: Box<dyn Signer>,
}

impl Wallet {
    pub fn new(name: &str, seed: &[u8; 32]) -> Result<Self> {
        Self::with_identity(name, DEFAULT_BACKEND.generate_from_seed(seed)?)
    }

    /// A wallet the devnet holds itself (the faucet, the chain's own
    /// wallets, named devnet wallets): it signs deterministically, so a
    /// replayed journal makes the very same transactions, with the same ids
    /// (QW-34). Its seed is on the node anyway. People's own wallets use
    /// `new`, which signs hedged.
    pub fn devnet(name: &str, seed: &[u8; 32]) -> Result<Self> {
        Self::with_identity(
            name,
            DEFAULT_BACKEND.generate_deterministic_from_seed(seed)?,
        )
    }

    fn with_identity(name: &str, identity: Box<dyn Signer>) -> Result<Self> {
        Ok(Self {
            name: name.to_string(),
            address: address_of(DEFAULT_BACKEND.id(), &identity.public_key()),
            identity,
        })
    }

    /// Signs an announcement of `vote_key` (see `announce.rs`): how a
    /// founding validator is named in a genesis file (`activation_slot` 0),
    /// and how an account applies for a seat or rotates its key later.
    ///
    /// `chain` is the chain it is for: `ChainId::founding(network)` for a
    /// founder in a genesis file, the running chain's id otherwise.
    pub fn announce(
        &mut self,
        chain: ChainId,
        seq: u32,
        activation_slot: u64,
        vote_key: &PublicKey,
    ) -> Result<Vec<u8>> {
        announce::build(
            chain,
            DEFAULT_BACKEND,
            &mut *self.identity,
            seq,
            activation_slot,
            vote_key,
        )
    }

    /// Signs `message` for a contract to check with `ctx.verify`: the wire
    /// format (`[scheme][public key][signature]`) over
    /// `CONTRACT_MESSAGE_DOMAIN || message`, so it can never pass as a
    /// transaction.
    ///
    /// It is valid only for `contract`, on `chain` (QW-23).
    pub fn sign_for_contract(
        &mut self,
        chain: ChainId,
        contract: Address,
        message: &[u8],
    ) -> Result<Vec<u8>> {
        let signed = crate::contracts::contract_message(chain, contract, message);
        let signature = self.identity.sign(&signed)?;
        Ok(qwill_crypto::wire::encode(
            DEFAULT_BACKEND,
            &self.identity.public_key(),
            &signature,
        ))
    }

    /// Signs a transaction, for `chain`, as this wallet's account.
    pub fn sign_tx(&mut self, chain: ChainId, nonce: u64, body: Body) -> Result<SignedTx> {
        SignedTx::sign(chain, DEFAULT_BACKEND, &mut *self.identity, nonce, body)
    }

    /// Signs `body` offering `fees` (`None`: the floor price, no tip).
    pub fn sign_tx_with(
        &mut self,
        chain: ChainId,
        nonce: u64,
        fees: Option<crate::tx::FeeCaps>,
        body: Body,
    ) -> Result<SignedTx> {
        SignedTx::sign_with(
            chain,
            DEFAULT_BACKEND,
            &mut *self.identity,
            nonce,
            fees,
            body,
        )
    }
}
