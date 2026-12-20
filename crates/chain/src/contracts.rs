//! The contract registry: every piece of code on the chain, every deployed
//! contract, and each contract's own storage.
//!
//! ```text
//! code hash      ->  code (native or RISC-V)        many contracts can share one
//! contract address  ->  { code hash, State }
//! ```
//!
//! Dev notes:
//! - **Code and contracts are separate.** Deploying a program puts its code on the
//!   chain under its hash; any contract can then make more contracts running the
//!   same code with `ctx.deploy(code_hash, ..)` (a factory), without
//!   uploading it again.
//! - **Transactions run in a journal** (`qwill_contracts::world`): calls between
//!   contracts, coins moving, contracts made by contracts, events. `World` is what
//!   the journal reads (this registry plus the ledger); `apply` writes the
//!   finished journal back, all at once, only if the transaction succeeded.
//! - **One `State` per contract.** Two contracts never share storage.
//! - **Native or RISC-V, same interface.** A native contract is a Rust function
//!   compiled into the node (like `ManagedToken::dispatch`); a RISC-V contract is
//!   uploaded bytes run by `qwill-vm`. Callers cannot tell which is which,
//!   and the parity tests prove they behave the same.
//! - **Deploy runs the setup call.** If it fails, NOTHING is registered, so
//!   there are no half-set-up contracts.
//! - **Built-in contracts.** `Registry::with_built_ins` is what a new chain starts
//!   with: `Spaces` (small websites, see `qwill_contracts::Spaces`),
//!   `Streams` (names, profiles and posts, see `qwill_contracts::Streams`) and
//!   `Media` (files paid for on the chain, kept beside it; `qwill_contracts::Media`)
//!   and `Tokens` (makes a token in one call; `qwill_contracts::Tokens`). The
//!   code every token made by `Tokens` runs (`ManagedToken`, named
//!   `TOKEN_CODE_NAME`) is put on the chain with them, without a contract.
//!   They are deployed by `Address::ZERO` at slot 0 with a fixed salt, so
//!   their addresses are the same on every chain and every node. Because they
//!   are compiled into the node, every node must run the same version;
//!   changing their rules is a hard fork, like changing any other rule.
//! - **Signatures a contract checks** (`ctx.verify`) are over
//!   `CONTRACT_MESSAGE_DOMAIN || chain id || contract || message`, never the
//!   bare message: nothing a person signs for a contract can be replayed as a
//!   transaction (EIP-191), to another contract, or on another network or
//!   chain (EIP-712; QW-23). Only post-quantum schemes count (QW-22).
//! - **Not built:** upgrades, deleting a contract, and saving the registry to
//!   disk (the journal replays it).

use crate::address::{address_of, contract_address, native_code_hash, program_code_hash};
use crate::codec::{Put, Reader};
use crate::error::{Error, Result};
use crate::hash::Hash;
use crate::ledger::{Coin, Ledger};
use crate::network::ChainId;
use qwill_contracts::{
    collections_method, create, execute, media_method, sources_method, space_method, stream_method,
    tokens_method, Address, Amount, Asset, Backend, Call, Changes, CodeHash, Collections, Context,
    Create, Editions, Event, HashKind, Journal, ManagedToken, Media, Nft, Outcome, Sources, Spaces,
    State, Streams, Tokens,
};
use qwill_vm::{Program, Vm};
use sha2::{Digest as _, Sha256};
use sha3::{Keccak256, Sha3_256};
use std::collections::BTreeMap;

/// Who deploys the chain's built-in contracts. Nobody holds a key for it.
const BUILT_IN_DEPLOYER: Address = Address::ZERO;
/// The name (and so the code id) of the Spaces contract.
const SPACES_NAME: &str = "qwill/spaces";
/// Gas for a built-in contract's setup call.
const BUILT_IN_GAS: u64 = 100_000;
/// What every message a contract checks a signature on starts with.
pub const CONTRACT_MESSAGE_DOMAIN: &[u8] = b"qwill/contract-message/v1\0";

/// What a signature for `contract` on `chain` signs: see `ctx.verify`.
pub fn contract_message(chain: ChainId, contract: Address, message: &[u8]) -> Vec<u8> {
    [
        CONTRACT_MESSAGE_DOMAIN,
        &chain.to_bytes(),
        &contract.0,
        message,
    ]
    .concat()
}

/// Where the Spaces contract lives, on every chain.
pub fn spaces_address() -> Address {
    contract_address(BUILT_IN_DEPLOYER, 0, &native_code_hash(SPACES_NAME))
}

/// The name (and so the code id) of the Streams contract.
const STREAMS_NAME: &str = "qwill/streams";

/// Where the Streams contract lives, on every chain.
pub fn streams_address() -> Address {
    contract_address(BUILT_IN_DEPLOYER, 0, &native_code_hash(STREAMS_NAME))
}

/// The name (and so the code id) of the Media contract.
const MEDIA_NAME: &str = "qwill/media";

/// Where the Media contract lives, on every chain.
pub fn media_address() -> Address {
    contract_address(BUILT_IN_DEPLOYER, 0, &native_code_hash(MEDIA_NAME))
}

/// The name (and so the code id) of the Tokens factory.
const TOKENS_NAME: &str = "qwill/tokens";

/// The name of the code every token made by `Tokens` runs: `ManagedToken`.
pub const TOKEN_CODE_NAME: &str = "qwill/managed-token";

/// Where the Tokens factory lives, on every chain.
pub fn tokens_address() -> Address {
    contract_address(BUILT_IN_DEPLOYER, 0, &native_code_hash(TOKENS_NAME))
}

/// The name (and so the code id) of the Sources contract.
const SOURCES_NAME: &str = "qwill/sources";

/// Where the Sources contract lives (published source code and who rebuilt
/// it), on every chain.
pub fn sources_address() -> Address {
    contract_address(BUILT_IN_DEPLOYER, 0, &native_code_hash(SOURCES_NAME))
}

/// The name of the NFT factory (`qwill_contracts::Collections`).
const COLLECTIONS_NAME: &str = "qwill/collections";
/// The code one-of-a-kind collections run (`qwill_contracts::Nft`).
pub const NFT_CODE_NAME: &str = "qwill/nft";
/// The code edition collections run (`qwill_contracts::Editions`).
pub const EDITIONS_CODE_NAME: &str = "qwill/editions";

/// Where the NFT factory lives, on every chain.
pub fn collections_address() -> Address {
    contract_address(BUILT_IN_DEPLOYER, 0, &native_code_hash(COLLECTIONS_NAME))
}

/// The code hash of `Nft` collections (made by `Collections` or deployed
/// with `Deploy` naming this code).
pub fn nft_code_hash() -> Hash {
    native_code_hash(NFT_CODE_NAME)
}

/// The code hash of `Editions` collections.
pub fn editions_code_hash() -> Hash {
    native_code_hash(EDITIONS_CODE_NAME)
}

/// The code hash of tokens made by `Tokens`.
pub fn token_code_hash() -> Hash {
    native_code_hash(TOKEN_CODE_NAME)
}

/// The built-ins' ABI manifests (the format `#[contract]` writes), so wallets
/// and explorers can say what a call to them does. Only the methods people
/// sign are listed, plus the views tools use most.
const SPACES_ABI: &str = r#"{"qwill_abi":1,"name":"Spaces","methods":[{"id":1,"name":"create","kind":"call","payable":false,"args":[{"name":"name","type":"string"},{"name":"html","type":"string"},{"name":"js","type":"string"},{"name":"css","type":"string"}],"returns":["u64"]},{"id":2,"name":"update","kind":"call","payable":false,"args":[{"name":"space","type":"u64"},{"name":"name","type":"string"},{"name":"html","type":"string"},{"name":"js","type":"string"},{"name":"css","type":"string"}],"returns":[]},{"id":3,"name":"set","kind":"call","payable":false,"args":[{"name":"space","type":"u64"},{"name":"key","type":"string"},{"name":"value","type":"string"}],"returns":[]}],"events":[]}"#;
const STREAMS_ABI: &str = r#"{"qwill_abi":1,"name":"Streams","methods":[{"id":1,"name":"claim_name","kind":"call","payable":false,"args":[{"name":"name","type":"string"}],"returns":[]},{"id":2,"name":"set_profile","kind":"call","payable":false,"args":[{"name":"display","type":"string"},{"name":"bio","type":"string"},{"name":"link","type":"string"},{"name":"avatar","type":"string"}],"returns":[]},{"id":3,"name":"post","kind":"call","payable":false,"args":[{"name":"text","type":"string"},{"name":"reply_to","type":"u64"},{"name":"media","type":"string"}],"returns":["u64"]},{"id":4,"name":"like","kind":"call","payable":false,"args":[{"name":"post","type":"u64"}],"returns":[]},{"id":5,"name":"unlike","kind":"call","payable":false,"args":[{"name":"post","type":"u64"}],"returns":[]},{"id":9,"name":"owner_of","kind":"view","payable":false,"args":[{"name":"name","type":"string"}],"returns":["address"]},{"id":11,"name":"post_count","kind":"view","payable":false,"args":[],"returns":["u64"]}],"events":[]}"#;
const TOKENS_ABI: &str = r#"{"qwill_abi":1,"name":"Tokens","methods":[{"id":1,"name":"create","kind":"call","payable":false,"args":[{"name":"name","type":"string"},{"name":"symbol","type":"string"},{"name":"decimals","type":"u8"},{"name":"supply","type":"units"}],"returns":["address"]},{"id":8,"name":"count","kind":"view","payable":false,"args":[],"returns":["u64"]},{"id":9,"name":"at","kind":"view","payable":false,"args":[{"name":"index","type":"u64"}],"returns":["address","address","u64"]}],"events":[]}"#;
/// What a token made by `Tokens` answers to (`ManagedToken`).
pub const TOKEN_ABI: &str = r#"{"qwill_abi":1,"name":"ManagedToken","methods":[{"id":0,"name":"deploy","kind":"setup","payable":false,"args":[{"name":"admin","type":"address"},{"name":"initial_supply","type":"units"}],"returns":[]},{"id":15,"name":"deploy_with_metadata","kind":"setup","payable":false,"args":[{"name":"admin","type":"address"},{"name":"initial_supply","type":"units"},{"name":"name","type":"string"},{"name":"symbol","type":"string"},{"name":"decimals","type":"u8"}],"returns":[]},{"id":1,"name":"transfer","kind":"call","payable":false,"args":[{"name":"to","type":"address"},{"name":"amount","type":"units"}],"returns":[]},{"id":2,"name":"transfer_from","kind":"call","payable":false,"args":[{"name":"from","type":"address"},{"name":"to","type":"address"},{"name":"amount","type":"units"}],"returns":[]},{"id":3,"name":"approve","kind":"call","payable":false,"args":[{"name":"spender","type":"address"},{"name":"amount","type":"units"}],"returns":[]},{"id":4,"name":"burn","kind":"call","payable":false,"args":[{"name":"amount","type":"units"}],"returns":[]},{"id":5,"name":"mint","kind":"call","payable":false,"args":[{"name":"to","type":"address"},{"name":"amount","type":"units"}],"returns":[]},{"id":6,"name":"pause","kind":"call","payable":false,"args":[],"returns":[]},{"id":7,"name":"unpause","kind":"call","payable":false,"args":[],"returns":[]},{"id":8,"name":"total_supply","kind":"view","payable":false,"args":[],"returns":["units"]},{"id":9,"name":"balance_of","kind":"view","payable":false,"args":[{"name":"account","type":"address"}],"returns":["units"]},{"id":10,"name":"allowance","kind":"view","payable":false,"args":[{"name":"owner","type":"address"},{"name":"spender","type":"address"}],"returns":["units"]},{"id":11,"name":"paused","kind":"view","payable":false,"args":[],"returns":["bool"]},{"id":12,"name":"name","kind":"view","payable":false,"args":[],"returns":["string"]},{"id":13,"name":"symbol","kind":"view","payable":false,"args":[],"returns":["string"]},{"id":14,"name":"decimals","kind":"view","payable":false,"args":[],"returns":["u8"]}],"events":[]}"#;
/// What an `Nft` collection answers to.
pub const NFT_ABI: &str = r#"{"qwill_abi":1,"name":"Nft","methods":[{"id":0,"name":"deploy","kind":"setup","payable":false,"args":[{"name":"admin","type":"address"},{"name":"name","type":"string"},{"name":"symbol","type":"string"}],"returns":[]},{"id":1,"name":"transfer","kind":"call","payable":false,"args":[{"name":"to","type":"address"},{"name":"id","type":"u64"}],"returns":[]},{"id":2,"name":"transfer_from","kind":"call","payable":false,"args":[{"name":"from","type":"address"},{"name":"to","type":"address"},{"name":"id","type":"u64"}],"returns":[]},{"id":3,"name":"approve","kind":"call","payable":false,"args":[{"name":"approved","type":"address"},{"name":"id","type":"u64"}],"returns":[]},{"id":4,"name":"burn","kind":"call","payable":false,"args":[{"name":"id","type":"u64"}],"returns":[]},{"id":5,"name":"mint","kind":"call","payable":false,"args":[{"name":"to","type":"address"},{"name":"uri","type":"string"}],"returns":["u64"]},{"id":6,"name":"set_approval_for_all","kind":"call","payable":false,"args":[{"name":"operator","type":"address"},{"name":"approved","type":"bool"}],"returns":[]},{"id":7,"name":"set_minter","kind":"call","payable":false,"args":[{"name":"account","type":"address"},{"name":"allowed","type":"bool"}],"returns":[]},{"id":8,"name":"total_supply","kind":"view","payable":false,"args":[],"returns":["units"]},{"id":9,"name":"balance_of","kind":"view","payable":false,"args":[{"name":"account","type":"address"}],"returns":["units"]},{"id":10,"name":"owner_of","kind":"view","payable":false,"args":[{"name":"id","type":"u64"}],"returns":["address"]},{"id":11,"name":"get_approved","kind":"view","payable":false,"args":[{"name":"id","type":"u64"}],"returns":["address"]},{"id":12,"name":"name","kind":"view","payable":false,"args":[],"returns":["string"]},{"id":13,"name":"symbol","kind":"view","payable":false,"args":[],"returns":["string"]},{"id":14,"name":"is_approved_for_all","kind":"view","payable":false,"args":[{"name":"owner","type":"address"},{"name":"operator","type":"address"}],"returns":["bool"]},{"id":15,"name":"token_uri","kind":"view","payable":false,"args":[{"name":"id","type":"u64"}],"returns":["string"]},{"id":16,"name":"minted","kind":"view","payable":false,"args":[],"returns":["u64"]}],"events":[]}"#;
/// What an `Editions` collection answers to.
pub const EDITIONS_ABI: &str = r#"{"qwill_abi":1,"name":"Editions","methods":[{"id":0,"name":"deploy","kind":"setup","payable":false,"args":[{"name":"admin","type":"address"},{"name":"name","type":"string"},{"name":"symbol","type":"string"}],"returns":[]},{"id":1,"name":"transfer_from","kind":"call","payable":false,"args":[{"name":"from","type":"address"},{"name":"to","type":"address"},{"name":"id","type":"u64"},{"name":"amount","type":"units"}],"returns":[]},{"id":3,"name":"create","kind":"call","payable":false,"args":[{"name":"uri","type":"string"}],"returns":["u64"]},{"id":4,"name":"burn","kind":"call","payable":false,"args":[{"name":"from","type":"address"},{"name":"id","type":"u64"},{"name":"amount","type":"units"}],"returns":[]},{"id":5,"name":"mint","kind":"call","payable":false,"args":[{"name":"to","type":"address"},{"name":"id","type":"u64"},{"name":"amount","type":"units"}],"returns":[]},{"id":6,"name":"set_approval_for_all","kind":"call","payable":false,"args":[{"name":"operator","type":"address"},{"name":"approved","type":"bool"}],"returns":[]},{"id":7,"name":"set_minter","kind":"call","payable":false,"args":[{"name":"account","type":"address"},{"name":"allowed","type":"bool"}],"returns":[]},{"id":8,"name":"total_supply","kind":"view","payable":false,"args":[{"name":"id","type":"u64"}],"returns":["units"]},{"id":9,"name":"balance_of","kind":"view","payable":false,"args":[{"name":"account","type":"address"},{"name":"id","type":"u64"}],"returns":["units"]},{"id":11,"name":"editions","kind":"view","payable":false,"args":[],"returns":["u64"]},{"id":12,"name":"name","kind":"view","payable":false,"args":[],"returns":["string"]},{"id":13,"name":"symbol","kind":"view","payable":false,"args":[],"returns":["string"]},{"id":14,"name":"is_approved_for_all","kind":"view","payable":false,"args":[{"name":"owner","type":"address"},{"name":"operator","type":"address"}],"returns":["bool"]},{"id":15,"name":"uri","kind":"view","payable":false,"args":[{"name":"id","type":"u64"}],"returns":["string"]}],"events":[]}"#;
const COLLECTIONS_ABI: &str = r#"{"qwill_abi":1,"name":"Collections","methods":[{"id":1,"name":"create_nft","kind":"call","payable":false,"args":[{"name":"name","type":"string"},{"name":"symbol","type":"string"}],"returns":["address"]},{"id":2,"name":"create_editions","kind":"call","payable":false,"args":[{"name":"name","type":"string"},{"name":"symbol","type":"string"}],"returns":["address"]},{"id":8,"name":"count","kind":"view","payable":false,"args":[],"returns":["u64"]},{"id":9,"name":"at","kind":"view","payable":false,"args":[{"name":"index","type":"u64"}],"returns":["address","address","u64","u8"]}],"events":[]}"#;
const SOURCES_ABI: &str = r#"{"qwill_abi":1,"name":"Sources","methods":[{"id":1,"name":"publish","kind":"call","payable":false,"args":[{"name":"contract","type":"address"},{"name":"bundle","type":"bytes"}],"returns":["u64"]},{"id":2,"name":"attest","kind":"call","payable":false,"args":[{"name":"id","type":"u64"},{"name":"built_hash","type":"bytes"}],"returns":["bool"]},{"id":8,"name":"count_for","kind":"view","payable":false,"args":[{"name":"contract","type":"address"}],"returns":["u64"]}],"events":[]}"#;
const MEDIA_ABI: &str = r#"{"qwill_abi":1,"name":"Media","methods":[{"id":1,"name":"add","kind":"call","payable":false,"args":[{"name":"cid","type":"bytes"},{"name":"size","type":"u64"},{"name":"type","type":"string"}],"returns":[]}],"events":[]}"#;

/// A contract compiled into the node: the same function VM contracts run.
pub type NativeEntry = fn(&mut Context<'_>, &[u8]) -> qwill_contracts::Result<Vec<u8>>;

#[derive(Clone)]
enum Code {
    Native(NativeEntry),
    Program(Program),
}

struct Contract {
    code_hash: Hash,
    state: State,
}

/// What a successful deploy tells you.
#[derive(Debug)]
pub struct Deployed {
    pub address: Address,
    pub events: Vec<Event>,
    pub emitters: Vec<Address>,
    pub gas_used: u64,
}

#[derive(Default)]
pub struct Registry {
    codes: BTreeMap<Hash, Code>,
    /// The ABI manifests that came with RISC-V code (`qwill_vm::abi_of`), by
    /// code hash. A description for tools; nothing on the chain reads it.
    abis: BTreeMap<Hash, String>,
    contracts: BTreeMap<Address, Contract>,
    /// The chain this registry belongs to, for contract-message signatures.
    /// `None` outside a chain, where `ctx.verify` is unsupported.
    chain: Option<ChainId>,
    /// Each contract's root (`contract_root`), kept until its storage changes.
    roots: std::cell::RefCell<BTreeMap<Address, Hash>>,
    /// The call frames of the last call or deploy run (`take_last_calls`).
    /// For explorers; nothing on the chain reads it.
    last_calls: std::cell::RefCell<Vec<qwill_contracts::Frame>>,
}

impl Registry {
    /// Ties the registry to its chain (done once, when the chain starts).
    pub fn set_chain(&mut self, chain: ChainId) {
        self.chain = Some(chain);
    }
}

/// What a transaction runs against: the registry and (on the chain) the
/// ledger. Without a ledger, every balance is 0 and coins cannot move.
pub struct World<'c> {
    registry: &'c Registry,
    ledger: Option<&'c Ledger>,
}

impl Backend for World<'_> {
    fn storage(&self, contract: Address, key: &[u8]) -> Option<Vec<u8>> {
        self.registry
            .contracts
            .get(&contract)?
            .state
            .get(key)
            .cloned()
    }

    fn balance(&self, who: Address, asset: Asset) -> Option<Amount> {
        let coin = Coin::from_asset(asset)?;
        Some(self.ledger.map_or(0, |ledger| ledger.balance_of(coin, who)))
    }

    fn code_of(&self, contract: Address) -> Option<CodeHash> {
        self.registry.contracts.get(&contract).map(|s| s.code_hash)
    }

    fn has_code(&self, code: &CodeHash) -> bool {
        self.registry.codes.contains_key(code)
    }

    fn contract_address(&self, deployer: Address, salt: u64, code: &CodeHash) -> Address {
        contract_address(deployer, salt, code)
    }

    fn run(
        &self,
        code: &CodeHash,
        ctx: &mut Context<'_>,
        input: &[u8],
    ) -> qwill_contracts::Result<Vec<u8>> {
        match self.registry.codes.get(code) {
            Some(Code::Native(entry)) => entry(ctx, input),
            Some(Code::Program(program)) => program.run(ctx, input),
            None => Err(qwill_contracts::Error::NoSuchCode),
        }
    }

    fn verify_gas(&self, signature: &[u8]) -> u64 {
        match signature.first() {
            Some(&id) if id == qwill_crypto::schemes::ids::SLH_DSA => {
                qwill_contracts::gas::VERIFY_SLOW
            }
            _ => qwill_contracts::gas::VERIFY,
        }
    }

    fn hash(&self, kind: HashKind, data: &[u8]) -> Option<[u8; 32]> {
        Some(match kind {
            HashKind::Sha256 => Sha256::digest(data).into(),
            HashKind::Sha3_256 => Sha3_256::digest(data).into(),
            HashKind::Keccak256 => Keccak256::digest(data).into(),
            HashKind::Blake3 => *blake3::hash(data).as_bytes(),
        })
    }

    fn verify(
        &self,
        signature: &[u8],
        message: &[u8],
        verifier: Address,
    ) -> qwill_contracts::Result<Option<Address>> {
        let chain = self
            .registry
            .chain
            .ok_or(qwill_contracts::Error::Unsupported)?;
        let signed = contract_message(chain, verifier, message);
        Ok(match qwill_crypto::wire::verify(&signed, signature) {
            // A scheme a quantum computer can break proves nothing (QW-22).
            Ok(scheme) if !scheme.quantum_safe() => None,
            Ok(scheme) => {
                let (_, public_key, _) =
                    qwill_crypto::wire::parse(signature).expect("verified, so it parses");
                Some(address_of(scheme.id(), public_key))
            }
            Err(_) => None,
        })
    }
}

/// What one transaction's run of the contracts produced.
pub struct Ran<T> {
    pub outcome: Outcome<T>,
    /// The finished journal, if the run succeeded and should be applied.
    pub changes: Option<Changes>,
}

impl Registry {
    /// The contracts every chain starts with.
    pub fn with_built_ins() -> Result<Self> {
        let mut registry = Self::default();
        for (name, entry, init) in [
            (
                SPACES_NAME,
                Spaces::dispatch as NativeEntry,
                space_method::DEPLOY,
            ),
            (STREAMS_NAME, Streams::dispatch, stream_method::DEPLOY),
            (MEDIA_NAME, Media::dispatch, media_method::DEPLOY),
            (SOURCES_NAME, Sources::dispatch, sources_method::DEPLOY),
        ] {
            registry.deploy_native(BUILT_IN_DEPLOYER, 0, name, entry, &[init], 0, BUILT_IN_GAS)?;
        }
        // The code tokens run, then the factory that makes them.
        registry.add_code(token_code_hash(), Code::Native(ManagedToken::dispatch));
        registry.set_native_abi(token_code_hash(), TOKEN_ABI);
        let init = qwill_contracts::Writer::new()
            .byte(tokens_method::DEPLOY)
            .bytes(&token_code_hash())
            .finish();
        registry.deploy_native(
            BUILT_IN_DEPLOYER,
            0,
            TOKENS_NAME,
            Tokens::dispatch,
            &init,
            0,
            BUILT_IN_GAS,
        )?;
        registry.set_native_abi(native_code_hash(TOKENS_NAME), TOKENS_ABI);
        // NFT collections: the two codes, then their factory.
        registry.add_code(nft_code_hash(), Code::Native(Nft::dispatch));
        registry.set_native_abi(nft_code_hash(), NFT_ABI);
        registry.add_code(editions_code_hash(), Code::Native(Editions::dispatch));
        registry.set_native_abi(editions_code_hash(), EDITIONS_ABI);
        let init = qwill_contracts::Writer::new()
            .byte(collections_method::DEPLOY)
            .bytes(&nft_code_hash())
            .bytes(&editions_code_hash())
            .finish();
        registry.deploy_native(
            BUILT_IN_DEPLOYER,
            0,
            COLLECTIONS_NAME,
            Collections::dispatch,
            &init,
            0,
            BUILT_IN_GAS,
        )?;
        registry.set_native_abi(native_code_hash(COLLECTIONS_NAME), COLLECTIONS_ABI);
        registry.set_native_abi(native_code_hash(SPACES_NAME), SPACES_ABI);
        registry.set_native_abi(native_code_hash(STREAMS_NAME), STREAMS_ABI);
        registry.set_native_abi(native_code_hash(MEDIA_NAME), MEDIA_ABI);
        registry.set_native_abi(native_code_hash(SOURCES_NAME), SOURCES_ABI);
        Ok(registry)
    }

    /// Writes every RISC-V program (built-ins are part of the node, not the
    /// snapshot) and every contract with its storage (`snapshot.rs`).
    pub(crate) fn snapshot_write(&self, mut put: Put) -> Put {
        let programs: Vec<&Program> = self
            .codes
            .values()
            .filter_map(|code| match code {
                Code::Program(program) => Some(program),
                Code::Native(_) => None,
            })
            .collect();
        put = put.u64(programs.len() as u64);
        for program in programs {
            put = put.bytes(program.elf());
        }
        put = put.u64(self.contracts.len() as u64);
        for (address, contract) in &self.contracts {
            put = put
                .address(*address)
                .raw(&contract.code_hash)
                .u64(contract.state.len() as u64);
            for (key, value) in contract.state.entries() {
                put = put.bytes(key).bytes(value);
            }
        }
        put
    }

    /// Reads what `snapshot_write` wrote into a registry that holds the
    /// built-ins (`with_built_ins`): the programs are loaded (and so
    /// checked) again, and every contract, built-ins included, takes the
    /// storage the snapshot gives it.
    pub(crate) fn snapshot_read(&mut self, vm: &Vm, reader: &mut Reader) -> Result<()> {
        let count = reader.u64("number of programs")?;
        for _ in 0..count {
            let elf = reader.bytes("program")?;
            let program = vm
                .load(&elf)
                .map_err(|why| Error::BadProgram(why.to_string()))?;
            if !self.add_program(program_code_hash(&elf), program, &elf) {
                return Err(Error::Malformed("a program given twice"));
            }
        }
        let count = reader.u64("number of contracts")?;
        let mut contracts = BTreeMap::new();
        let mut last: Option<Address> = None;
        for _ in 0..count {
            let address = reader.address("contract")?;
            if last.is_some_and(|l| l >= address) {
                return Err(Error::Malformed("contracts out of order"));
            }
            last = Some(address);
            let code_hash = reader.take_array::<32>("code hash")?;
            if !self.codes.contains_key(&code_hash) {
                return Err(Error::Malformed("a contract whose code is missing"));
            }
            let entries = reader.u64("number of stored values")?;
            let mut state = State::default();
            for _ in 0..entries {
                let key = reader.bytes("storage key")?;
                state.apply(key, Some(reader.bytes("stored value")?));
            }
            if state.len() as u64 != entries {
                return Err(Error::Malformed("a storage key given twice"));
            }
            contracts.insert(address, Contract { code_hash, state });
        }
        self.contracts = contracts;
        self.roots.borrow_mut().clear();
        Ok(())
    }

    /// One contract's root: its code hash and its storage's Merkle root,
    /// `node_hash(code, storage)`. Kept until a write touches the contract.
    pub fn contract_root(&self, contract: Address) -> Option<Hash> {
        if let Some(root) = self.roots.borrow().get(&contract) {
            return Some(*root);
        }
        let c = self.contracts.get(&contract)?;
        let root = crate::merkle::node_hash(&c.code_hash, &Self::storage_root(&c.state));
        self.roots.borrow_mut().insert(contract, root);
        Some(root)
    }

    fn storage_leaves(state: &State) -> Vec<(Vec<u8>, Vec<u8>)> {
        state
            .entries()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    fn storage_root(state: &State) -> Hash {
        crate::merkle::root(&Self::storage_leaves(state))
    }

    /// State-root leaves for the code on the chain: its hash, and 0 for code
    /// built into the node or 1 for a RISC-V program (whose bytes the hash
    /// covers).
    pub(crate) fn code_leaves(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.codes
            .iter()
            .map(|(hash, code)| {
                let kind = match code {
                    Code::Native(_) => 0,
                    Code::Program(_) => 1,
                };
                (hash.to_vec(), vec![kind])
            })
            .collect()
    }

    /// State-root leaves for the contracts: address → `contract_root`.
    pub(crate) fn contract_leaves(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.contracts
            .keys()
            .map(|a| {
                (
                    a.0.to_vec(),
                    self.contract_root(*a).unwrap_or_default().to_vec(),
                )
            })
            .collect()
    }

    /// A contract's code hash, storage root, and the proof of what `key`
    /// holds in its storage.
    pub fn prove_storage(
        &self,
        contract: Address,
        key: &[u8],
    ) -> Option<(Hash, Hash, Option<Vec<u8>>, crate::merkle::Proof)> {
        let c = self.contracts.get(&contract)?;
        let leaves = Self::storage_leaves(&c.state);
        let (value, proof) = crate::merkle::prove(&leaves, key);
        Some((c.code_hash, crate::merkle::root(&leaves), value, proof))
    }

    /// The call frames of the last call or deploy this registry ran, leaving
    /// none (see `qwill_contracts::Frame`).
    pub fn take_last_calls(&self) -> Vec<qwill_contracts::Frame> {
        std::mem::take(&mut *self.last_calls.borrow_mut())
    }

    /// The registry as a transaction sees it.
    pub fn world<'c>(&'c self, ledger: Option<&'c Ledger>) -> World<'c> {
        World {
            registry: self,
            ledger,
        }
    }

    /// Deploys a contract that is compiled into the node. `name` identifies the
    /// code (it is hashed into the address), `init` is the setup call.
    #[allow(clippy::too_many_arguments)]
    pub fn deploy_native(
        &mut self,
        deployer: Address,
        salt: u64,
        name: &str,
        entry: NativeEntry,
        init: &[u8],
        slot: u64,
        gas_limit: u64,
    ) -> Result<Deployed> {
        let code_hash = native_code_hash(name);
        let added = self.add_code(code_hash, Code::Native(entry));
        let ran = self.run_create(None, deployer, code_hash, salt, &[], init, slot, gas_limit);
        self.finish_deploy(
            ran,
            code_hash,
            added,
            contract_address(deployer, salt, &code_hash),
            None,
        )
    }

    /// Deploys a contract from RISC-V ELF bytes, without coins (tests and tools).
    /// The VM checks the bytes first; a contract it refuses is never registered.
    #[allow(clippy::too_many_arguments)]
    pub fn deploy_program(
        &mut self,
        vm: &Vm,
        deployer: Address,
        salt: u64,
        elf: &[u8],
        init: &[u8],
        slot: u64,
        gas_limit: u64,
    ) -> Result<Deployed> {
        let program = vm
            .load(elf)
            .map_err(|why| Error::BadProgram(why.to_string()))?;
        let code_hash = program_code_hash(elf);
        let added = self.add_program(code_hash, program, elf);
        let ran = self.run_create(None, deployer, code_hash, salt, &[], init, slot, gas_limit);
        self.finish_deploy(
            ran,
            code_hash,
            added,
            contract_address(deployer, salt, &code_hash),
            None,
        )
    }

    /// A deploy transaction: put the program on the chain and make a contract from
    /// it, its setup call carrying `value` from `deployer`, coins moving in
    /// `ledger`.
    #[allow(clippy::too_many_arguments)]
    pub fn deploy_program_tx(
        &mut self,
        vm: &Vm,
        ledger: &mut Ledger,
        deployer: Address,
        salt: u64,
        elf: &[u8],
        init: &[u8],
        value: &[(Asset, Amount)],
        slot: u64,
        gas_limit: u64,
    ) -> Result<Deployed> {
        let program = vm
            .load(elf)
            .map_err(|why| Error::BadProgram(why.to_string()))?;
        let code_hash = program_code_hash(elf);
        let added = self.add_program(code_hash, program, elf);
        let ran = self.run_create(
            Some(ledger),
            deployer,
            code_hash,
            salt,
            value,
            init,
            slot,
            gas_limit,
        );
        self.finish_deploy(
            ran,
            code_hash,
            added,
            contract_address(deployer, salt, &code_hash),
            Some(ledger),
        )
    }

    /// Calls a contract, with no coins and no ledger (tests and tools). `Err`
    /// means the call never ran (no such contract); a call that ran and failed
    /// is `Ok` with the failure inside the `Outcome`.
    pub fn call(
        &mut self,
        contract: Address,
        caller: Address,
        slot: u64,
        gas_limit: u64,
        input: &[u8],
    ) -> Result<Outcome<Vec<u8>>> {
        if !self.contains(contract) {
            return Err(Error::UnknownContract(contract));
        }
        let ran = self.run_call(None, contract, caller, &[], slot, gas_limit, input);
        if let Some(changes) = ran.changes {
            self.apply(changes, None);
        }
        Ok(ran.outcome)
    }

    /// A call transaction: `value` moves from `caller` to the contract first,
    /// and every coin the contracts move lands in `ledger`, all only if the
    /// call succeeds.
    #[allow(clippy::too_many_arguments)]
    pub fn call_tx(
        &mut self,
        ledger: &mut Ledger,
        contract: Address,
        caller: Address,
        value: &[(Asset, Amount)],
        slot: u64,
        gas_limit: u64,
        input: &[u8],
    ) -> Result<Outcome<Vec<u8>>> {
        if !self.contains(contract) {
            return Err(Error::UnknownContract(contract));
        }
        let ran = self.run_call(
            Some(ledger),
            contract,
            caller,
            value,
            slot,
            gas_limit,
            input,
        );
        if let Some(changes) = ran.changes {
            self.apply(changes, Some(ledger));
        }
        Ok(ran.outcome)
    }

    /// Like `call`, but never changes anything. For queries ("what is my
    /// balance?") and for previewing a call before sending it.
    pub fn dry_run(
        &self,
        contract: Address,
        caller: Address,
        slot: u64,
        gas_limit: u64,
        input: &[u8],
    ) -> Result<Outcome<Vec<u8>>> {
        self.dry_run_with(None, contract, caller, &[], slot, gas_limit, input)
    }

    /// `dry_run` with balances from `ledger` and coins attached.
    #[allow(clippy::too_many_arguments)]
    pub fn dry_run_with(
        &self,
        ledger: Option<&Ledger>,
        contract: Address,
        caller: Address,
        value: &[(Asset, Amount)],
        slot: u64,
        gas_limit: u64,
        input: &[u8],
    ) -> Result<Outcome<Vec<u8>>> {
        if !self.contains(contract) {
            return Err(Error::UnknownContract(contract));
        }
        Ok(self
            .run_call(ledger, contract, caller, value, slot, gas_limit, input)
            .outcome)
    }

    pub fn contains(&self, contract: Address) -> bool {
        self.contracts.contains_key(&contract)
    }

    /// Whether the contract at `contract` runs as a RISC-V program in the VM. `false` for a
    /// native contract, and for an address with no contract.
    pub fn is_program(&self, contract: Address) -> bool {
        self.contracts
            .get(&contract)
            .and_then(|s| self.codes.get(&s.code_hash))
            .is_some_and(|code| matches!(code, Code::Program(_)))
    }

    /// The code a contract runs.
    pub fn code_of(&self, contract: Address) -> Option<Hash> {
        self.contracts.get(&contract).map(|s| s.code_hash)
    }

    /// The ELF a program contract runs (`None` for a built-in or no contract).
    pub fn program_elf(&self, contract: Address) -> Option<&[u8]> {
        let hash = self.contracts.get(&contract)?.code_hash;
        match self.codes.get(&hash)? {
            Code::Program(program) => Some(program.elf()),
            Code::Native(_) => None,
        }
    }

    /// One value in a contract's storage.
    pub fn stored(&self, contract: Address, key: &[u8]) -> Option<&[u8]> {
        self.contracts
            .get(&contract)?
            .state
            .get(key)
            .map(Vec::as_slice)
    }

    /// Whether code with this hash is on the chain.
    pub fn has_code(&self, code: &Hash) -> bool {
        self.codes.contains_key(code)
    }

    /// Every contract with its code id and number of stored values, in address
    /// order. For explorers and the front end.
    pub fn list(&self) -> Vec<(Address, Hash, usize)> {
        self.contracts
            .iter()
            .map(|(address, contract)| (*address, contract.code_hash, contract.state.len()))
            .collect()
    }

    pub fn len(&self) -> usize {
        self.contracts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.contracts.is_empty()
    }

    /// The ABI manifest of the code a contract runs, if it came with one.
    pub fn abi_of(&self, contract: Address) -> Option<&str> {
        let code = self.contracts.get(&contract)?.code_hash;
        self.abis.get(&code).map(String::as_str)
    }

    /// The ABI manifest of some code, by hash.
    pub fn abi_of_code(&self, code: &Hash) -> Option<&str> {
        self.abis.get(code).map(String::as_str)
    }

    /// Describes a native contract's code (the built-ins), for tools.
    pub fn set_native_abi(&mut self, code: Hash, abi: &str) {
        self.abis.insert(code, abi.to_string());
    }

    fn add_program(&mut self, hash: Hash, program: Program, elf: &[u8]) -> bool {
        let added = self.add_code(hash, Code::Program(program));
        if added {
            if let Some(abi) = qwill_vm::abi_of(elf) {
                self.abis.insert(hash, abi);
            }
        }
        added
    }

    /// Adds code under its hash. `true` if it was not there before.
    fn add_code(&mut self, hash: Hash, code: Code) -> bool {
        if self.codes.contains_key(&hash) {
            return false;
        }
        self.codes.insert(hash, code);
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn run_call(
        &self,
        ledger: Option<&Ledger>,
        contract: Address,
        caller: Address,
        value: &[(Asset, Amount)],
        slot: u64,
        gas_limit: u64,
        input: &[u8],
    ) -> Ran<Vec<u8>> {
        let world = self.world(ledger);
        let mut journal = Journal::new();
        let outcome = execute(
            &world,
            &mut journal,
            Call {
                to: contract,
                caller,
                origin: caller,
                value,
                gas_limit,
                slot,
                read_only: false,
            },
            input,
        );
        *self.last_calls.borrow_mut() = journal.take_calls();
        let changes = outcome.result.is_ok().then(|| journal.finish());
        Ran { outcome, changes }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_create(
        &self,
        ledger: Option<&Ledger>,
        deployer: Address,
        code: Hash,
        salt: u64,
        value: &[(Asset, Amount)],
        init: &[u8],
        slot: u64,
        gas_limit: u64,
    ) -> Ran<Address> {
        let world = self.world(ledger);
        let mut journal = Journal::new();
        let outcome = create(
            &world,
            &mut journal,
            Create {
                deployer,
                origin: deployer,
                code,
                salt,
                value,
                gas_limit,
                slot,
            },
            init,
        );
        *self.last_calls.borrow_mut() = journal.take_calls();
        let changes = outcome.result.is_ok().then(|| journal.finish());
        Ran { outcome, changes }
    }

    fn finish_deploy(
        &mut self,
        ran: Ran<Address>,
        code_hash: Hash,
        added: bool,
        address: Address,
        ledger: Option<&mut Ledger>,
    ) -> Result<Deployed> {
        let outcome = ran.outcome;
        match (outcome.result, ran.changes) {
            (Ok(address), Some(changes)) => {
                self.apply(changes, ledger);
                Ok(Deployed {
                    address,
                    events: outcome.events,
                    emitters: outcome.emitters,
                    gas_used: outcome.gas_used,
                })
            }
            (Ok(_), None) => unreachable!("a successful run always has changes"),
            (Err(error), _) => {
                if added {
                    // Nobody ended up using it: do not keep code for free.
                    self.codes.remove(&code_hash);
                    self.abis.remove(&code_hash);
                }
                Err(match error {
                    qwill_contracts::Error::ContractExists => Error::AlreadyDeployed(address),
                    error => Error::InitFailed {
                        error,
                        gas_used: outcome.gas_used,
                    },
                })
            }
        }
    }

    /// Writes a finished, successful transaction's journal: new contracts, then
    /// storage, then balances.
    pub fn apply(&mut self, changes: Changes, ledger: Option<&mut Ledger>) {
        {
            let mut roots = self.roots.borrow_mut();
            for (address, _) in &changes.created {
                roots.remove(address);
            }
            for address in changes.storage.keys() {
                roots.remove(address);
            }
        }
        for (address, code_hash) in changes.created {
            self.contracts.insert(
                address,
                Contract {
                    code_hash,
                    state: State::default(),
                },
            );
        }
        for (address, writes) in changes.storage {
            let contract = self
                .contracts
                .get_mut(&address)
                .expect("the journal only writes to contracts that exist");
            for (key, value) in writes {
                contract.state.apply(key, value);
            }
        }
        if let Some(ledger) = ledger {
            for (who, asset, amount) in changes.balances {
                let coin = Coin::from_asset(asset).expect("the journal checks assets");
                ledger.set_coin(coin, who, amount);
            }
        }
    }
}
