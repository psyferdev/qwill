//! The on-chain runtime: the chain's rules for fees, transfers, nonces and
//! rewards, as an RV64IM program kept in chain state and replaced by vote.
//!
//! Dev notes:
//! - **Split of duties.** The runtime (see `runtime/` and `qwill-runtime-api`)
//!   decides what a transaction costs, whether it may run, how coins move, and
//!   how a block's reward and fees are shared. The node keeps what a runtime
//!   must not be able to break: signatures, consensus, seats, the contract VM,
//!   and the upgrade vote below.
//! - **Savepoints.** Every account write the runtime makes is logged. If the
//!   runtime crashes, runs out of gas, or breaks conservation, the node undoes
//!   its writes back to the last savepoint. A contract call, a deploy, a leave
//!   request or an upgrade vote is a savepoint: it cannot be undone from here,
//!   so the runtime gets at most one per transaction and the work before it is
//!   checked when it happens.
//! - **Conservation.** Between savepoints, the coins the runtime adds to
//!   balances minus the coins it takes away must equal the change it makes to
//!   total issuance. A runtime can change the rules for minting, never mint
//!   behind the ledger's back, so a balance can never outgrow `issued`.
//! - **Determinism.** A fresh `qwill-rv` machine per call, a fixed memory
//!   size and gas limit, and host answers that depend only on chain state.

use crate::codec::{Put, Reader};
use crate::contracts::Registry;
use crate::error::{Error, Result};
use crate::hash::{shake, Hash};
use crate::ledger::Ledger;
use crate::network::Network;
use crate::report::TxOutcome;
use crate::seats::{next_epoch_start, Seats};
use crate::settings::{
    MAX_RUNTIME_LEN, MAX_TX_GAS, RUNTIME_DOMAIN, SLOTS_PER_EPOCH, UPGRADE_DELAY_EPOCHS,
    UPGRADE_VOTE_EPOCHS,
};
use qwill_contracts::{Address, Asset};
use qwill_runtime_api as api;
use qwill_rv::{Config, Costs, Ctx, Flow, Machine};
use qwill_vm::Vm;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// The runtime every chain starts with. Rebuild with `runtime/build.sh`.
pub const GENESIS_RUNTIME: &[u8] = include_bytes!("../runtime/qwill-runtime.elf");

/// The id of a runtime: a hash of its code.
pub fn runtime_hash(code: &[u8]) -> Hash {
    shake(RUNTIME_DOMAIN, &[b"rv64im", code])
}

fn config() -> Config {
    Config {
        memory_size: api::MEMORY,
        costs: Costs::default(),
        stack_size: Some(api::STACK_SIZE),
    }
}

/// A runtime the node can run: checked once, cheap to clone.
#[derive(Clone)]
pub struct Runtime {
    code: Arc<[u8]>,
    hash: Hash,
    version: u32,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("version", &self.version)
            .field("bytes", &self.code.len())
            .finish()
    }
}

impl Runtime {
    /// The runtime a new chain starts with.
    pub fn genesis() -> Self {
        Self::load(GENESIS_RUNTIME).expect("the genesis runtime loads")
    }

    /// Checks `code` is a runtime: small enough, a program `qwill-rv` runs,
    /// and it answers `VERSION` with the right name.
    pub fn load(code: &[u8]) -> Result<Self> {
        let refused = |why: String| Error::UpgradeRefused(why);
        if code.len() > MAX_RUNTIME_LEN {
            return Err(refused(format!(
                "runtime is {} bytes, the limit is {MAX_RUNTIME_LEN}",
                code.len()
            )));
        }
        Machine::load(code, &config()).map_err(|why| refused(format!("not a runtime: {why}")))?;
        let mut runtime = Self {
            code: code.into(),
            hash: runtime_hash(code),
            version: 0,
        };
        let mut host = Host::new(Env::Bare);
        let out = runtime
            .run(&mut host, &[api::method::VERSION])
            .map_err(|why| refused(format!("runtime did not answer VERSION: {why}")))?;
        let version = api::Version::decode(&out)
            .ok_or_else(|| refused("runtime's VERSION answer is malformed".into()))?;
        if version.name != api::SPEC_NAME {
            return Err(refused("runtime has the wrong spec name".into()));
        }
        runtime.version = version.spec_version;
        Ok(runtime)
    }

    pub fn hash(&self) -> Hash {
        self.hash
    }

    pub fn version(&self) -> u32 {
        self.version
    }

    pub fn code(&self) -> &[u8] {
        &self.code
    }

    /// Runs every method once on throwaway state: a runtime that can't
    /// check, price, apply a transfer or end a block is refused before it
    /// can be voted in (QW-03).
    pub(crate) fn smoke_test(&self, network: Network) -> Result<()> {
        let fail = |what: &str, why: String| {
            Error::UpgradeRefused(format!("runtime failed its {what} check: {why}"))
        };
        let (alice, bob) = (Address([0xA1; 20]), Address([0xB0; 20]));
        let mut ledger = Ledger::default();
        ledger
            .mint(alice, 1_000_000_000)
            .map_err(|e| fail("setup", e.to_string()))?;
        let transfer = crate::tx::Body::Transfer {
            coin: crate::ledger::Coin::Native,
            to: bob,
            amount: 5,
        }
        .encode();
        let price = api::Price {
            base_fee: crate::settings::BASE_FEE_FLOOR,
            max_fee: crate::settings::BASE_FEE_FLOOR,
            tip: 0,
        };
        self.check(&ledger, network, alice, price, &transfer)
            .map_err(|e| fail("CHECK", e.to_string()))?;
        self.fee_cap(&ledger, network, &transfer, price.max_fee)
            .map_err(|e| fail("FEE_CAP", e.to_string()))?;
        self.params(&ledger, network, 0, 4)
            .map_err(|e| fail("PARAMS", e.to_string()))?;
        let (mut contracts, vm, mut seats) = (Registry::default(), Vm::new(), Seats::default());
        let world = World {
            ledger: &mut ledger,
            contracts: &mut contracts,
            vm: &vm,
            seats: &mut seats,
            network,
            slot: 1,
            sender: Some(alice),
        };
        match self.apply(world, 0, bob, price, &transfer) {
            Applied::Ran { applied, .. } if applied.outcome == api::outcome::MOVED => {}
            Applied::Ran { applied, .. } => {
                return Err(fail(
                    "APPLY",
                    format!("a plain transfer came back as outcome {}", applied.outcome),
                ))
            }
            Applied::Crashed { reason, .. } => return Err(fail("APPLY", reason)),
        }
        if ledger.balance(bob) != 5 {
            return Err(fail("APPLY", "a transfer of 5 did not arrive".into()));
        }
        let block = api::EndBlock {
            slot: 1,
            seats: 1,
            proposer: alice.0,
            txs_served: 1,
            voters: vec![alice.0],
        };
        let world = World {
            ledger: &mut ledger,
            contracts: &mut contracts,
            vm: &vm,
            seats: &mut seats,
            network,
            slot: 1,
            sender: None,
        };
        self.end_block(world, &block)
            .map_err(|why| fail("END_BLOCK", why))?;
        Ok(())
    }

    /// One call on a fresh machine. On any failure the host's writes since
    /// its last savepoint are undone.
    fn run(&self, host: &mut Host<'_>, input: &[u8]) -> std::result::Result<Vec<u8>, String> {
        host.input = input.to_vec();
        host.output.clear();
        host.exit = None;
        host.writes = 0;
        let result = (|| {
            let mut machine = Machine::load(&self.code, &config()).map_err(|e| e.to_string())?;
            machine
                .run(host, api::GAS_LIMIT)
                .map_err(|trap| trap.to_string())?;
            match host.exit {
                Some(0) => {}
                Some(code) => return Err(format!("runtime exited with code {code}")),
                None => return Err("runtime stopped without exiting".into()),
            }
            host.check_conserved()?;
            Ok(std::mem::take(&mut host.output))
        })();
        if result.is_err() {
            host.rollback();
        }
        result
    }

    /// `CHECK`: could `sender` pay for `body` now, at `price`?
    pub(crate) fn check(
        &self,
        ledger: &Ledger,
        network: Network,
        sender: Address,
        price: api::Price,
        body: &[u8],
    ) -> Result<()> {
        let mut host = Host::new(Env::Read { ledger, network });
        let input = api::Check {
            sender: sender.0,
            price,
            body,
        }
        .encode();
        let out = self.run(&mut host, &input).map_err(Error::Runtime)?;
        let verdict = api::Verdict::decode(&out)
            .ok_or_else(|| Error::Runtime("malformed CHECK answer".into()))?;
        match status_error(verdict.status, verdict.a, verdict.b) {
            None => Ok(()),
            Some(error) => Err(error),
        }
    }

    /// `FEE_CAP`: the most `body` can cost under this runtime, at
    /// `max_fee` per gas.
    pub(crate) fn fee_cap(
        &self,
        ledger: &Ledger,
        network: Network,
        body: &[u8],
        max_fee: u128,
    ) -> Result<u128> {
        let mut host = Host::new(Env::Read { ledger, network });
        let mut input = vec![api::method::FEE_CAP];
        input.extend_from_slice(&max_fee.to_le_bytes());
        input.extend_from_slice(body);
        let out = self.run(&mut host, &input).map_err(Error::Runtime)?;
        let mut r = api::Reader::new(&out);
        r.u128()
            .ok_or_else(|| Error::Runtime("malformed FEE_CAP answer".into()))
    }

    /// `PARAMS`: this runtime's numbers at `slot` with `seats` seats.
    pub(crate) fn params(
        &self,
        ledger: &Ledger,
        network: Network,
        slot: u64,
        seats: u32,
    ) -> Result<api::Params> {
        let mut host = Host::new(Env::Read { ledger, network });
        let out = self
            .run(&mut host, &api::ParamsAt { slot, seats }.encode())
            .map_err(Error::Runtime)?;
        api::Params::decode(&out).ok_or_else(|| Error::Runtime("malformed PARAMS answer".into()))
    }

    /// `APPLY`: runs one signed transaction. See [`Applied`].
    pub(crate) fn apply(
        &self,
        world: World<'_>,
        nonce: u64,
        proposer: Address,
        price: api::Price,
        body: &[u8],
    ) -> Applied {
        let slot = world.slot;
        let sender = world.sender.expect("APPLY has a sender");
        let mut host = Host::new(Env::Write(world));
        let input = api::Apply {
            slot,
            sender: sender.0,
            nonce,
            proposer: proposer.0,
            price,
            body,
        }
        .encode();
        let result = self.run(&mut host, &input);
        let effect = host.take_effect();
        match result {
            Ok(out) => match api::Applied::decode(&out) {
                Some(applied) => Applied::Ran { applied, effect },
                None => {
                    // Undo what it wrote since its last savepoint, as for
                    // any other crash: the report says it did not run (QW-27).
                    host.rollback();
                    Applied::Crashed {
                        reason: "malformed APPLY answer".into(),
                        effect,
                    }
                }
            },
            Err(reason) => Applied::Crashed { reason, effect },
        }
    }

    /// `END_BLOCK`: creates and shares the block's reward and fees.
    pub(crate) fn end_block(
        &self,
        world: World<'_>,
        block: &api::EndBlock,
    ) -> std::result::Result<api::Payouts, String> {
        let mut host = Host::new(Env::Write(world));
        let out = self.run(&mut host, &block.encode())?;
        match api::Payouts::decode(&out) {
            Some(payouts) => Ok(payouts),
            None => {
                host.rollback();
                Err("malformed END_BLOCK answer".into())
            }
        }
    }
}

/// What `APPLY` came to.
pub(crate) enum Applied {
    /// The runtime answered. `effect` is what a contract call, deploy, leave
    /// or upgrade vote did, if the transaction made one.
    Ran {
        applied: api::Applied,
        effect: Option<TxOutcome>,
    },
    /// The runtime failed. Its writes after the last savepoint were undone;
    /// if it had made a call (`effect`), that call's result stands.
    Crashed {
        reason: String,
        effect: Option<TxOutcome>,
    },
}

/// The error a runtime refusal stands for, or `None` for `OK`.
pub(crate) fn status_error(status: u8, a: u128, b: u128) -> Option<Error> {
    Some(match status {
        api::status::OK => return None,
        api::status::BAD_NONCE => Error::BadNonce {
            expected: a as u64,
            got: b as u64,
        },
        api::status::CANNOT_PAY_FEE => Error::CannotPayFee { have: a, need: b },
        api::status::INSUFFICIENT_FUNDS => Error::InsufficientFunds { have: a, need: b },
        api::status::UNKNOWN_KIND => Error::Malformed("transaction kind"),
        api::status::FEE_TOO_LOW => Error::FeeTooLow {
            base_fee: a,
            max_fee: b,
        },
        other => Error::Runtime(format!("unknown refusal {other}")),
    })
}

// ── The host ────────────────────────────────────────────────────────────

/// The parts of the chain a writing runtime call may touch.
pub(crate) struct World<'a> {
    pub ledger: &'a mut Ledger,
    pub contracts: &'a mut Registry,
    pub vm: &'a Vm,
    pub seats: &'a mut Seats,
    pub network: Network,
    pub slot: u64,
    /// The transaction's sender; `None` at the end of a block.
    pub sender: Option<Address>,
}

enum Env<'a> {
    /// No chain at all: only `VERSION` works.
    Bare,
    Read {
        ledger: &'a Ledger,
        network: Network,
    },
    Write(World<'a>),
}

/// An account write, with what it replaced.
enum Undo {
    Balance(Address, u128),
    Nonce(Address, u64),
    Issued(u128),
}

struct Host<'a> {
    env: Env<'a>,
    input: Vec<u8>,
    output: Vec<u8>,
    exit: Option<u64>,
    undo: Vec<Undo>,
    /// Coins added to and taken from balances since the last savepoint.
    raised: u128,
    lowered: u128,
    /// Total issuance at the last savepoint.
    issued_at_savepoint: u128,
    effect: Option<TxOutcome>,
    /// `SET_*` ecalls in the current call (see `MAX_HOST_WRITES`).
    writes: u64,
}

const MAX_OUTPUT: u64 = 1 << 20;

/// Most ledger writes one runtime call may make. `END_BLOCK` pays every
/// voter (4 writes each), so it gets 8 per seat; an `APPLY` needs a handful. A runtime
/// that wants more is broken or hostile, and could otherwise create millions
/// of accounts per call (QW-15).
const MAX_HOST_WRITES: u64 = 8 * crate::settings::MAX_SEATS as u64 + 64;

impl Host<'_> {
    /// Counts one ledger write against `MAX_HOST_WRITES`.
    fn count_write(&mut self) -> std::result::Result<(), String> {
        self.writes += 1;
        if self.writes > MAX_HOST_WRITES {
            return Err(format!(
                "runtime made more than {MAX_HOST_WRITES} ledger writes in one call"
            ));
        }
        Ok(())
    }
}

impl<'a> Host<'a> {
    fn new(env: Env<'a>) -> Self {
        let issued_at_savepoint = match &env {
            Env::Bare => 0,
            Env::Read { ledger, .. } => ledger.issued(),
            Env::Write(world) => world.ledger.issued(),
        };
        Self {
            env,
            input: Vec::new(),
            output: Vec::new(),
            exit: None,
            undo: Vec::new(),
            raised: 0,
            lowered: 0,
            issued_at_savepoint,
            effect: None,
            writes: 0,
        }
    }

    fn take_effect(&mut self) -> Option<TxOutcome> {
        self.effect.take()
    }

    fn ledger(&self) -> std::result::Result<&Ledger, String> {
        match &self.env {
            Env::Bare => Err("no chain state here".into()),
            Env::Read { ledger, .. } => Ok(ledger),
            Env::Write(world) => Ok(world.ledger),
        }
    }

    fn world(&mut self) -> std::result::Result<&mut World<'a>, String> {
        match &mut self.env {
            Env::Write(world) => Ok(world),
            _ => Err("this call cannot change the chain".into()),
        }
    }

    /// Undoes every write since the last savepoint.
    fn rollback(&mut self) {
        let Env::Write(world) = &mut self.env else {
            self.undo.clear();
            return;
        };
        while let Some(undo) = self.undo.pop() {
            match undo {
                Undo::Balance(who, old) => world.ledger.set_balance(who, old),
                Undo::Nonce(who, old) => world.ledger.set_nonce(who, old),
                Undo::Issued(old) => world.ledger.set_issued(old),
            }
        }
        self.raised = 0;
        self.lowered = 0;
    }

    /// The coins moved since the last savepoint add up.
    fn check_conserved(&self) -> std::result::Result<(), String> {
        let Env::Write(world) = &self.env else {
            return Ok(());
        };
        let left = self.raised.checked_add(self.issued_at_savepoint);
        let right = self.lowered.checked_add(world.ledger.issued());
        match (left, right) {
            (Some(l), Some(r)) if l == r => Ok(()),
            _ => Err("runtime broke conservation: balances and issuance disagree".into()),
        }
    }

    /// Before a step that cannot be undone: check, then forget the log.
    fn savepoint(&mut self) -> std::result::Result<(), String> {
        self.check_conserved()?;
        if self.effect.is_some() {
            return Err("a transaction makes at most one call".into());
        }
        self.undo.clear();
        self.raised = 0;
        self.lowered = 0;
        self.issued_at_savepoint = self.ledger()?.issued();
        Ok(())
    }

    fn address(cx: &Ctx<'_>, ptr: u64) -> std::result::Result<Address, String> {
        Ok(Address(cx.read(ptr, 20)?.try_into().expect("20 bytes")))
    }

    fn u128_at(cx: &Ctx<'_>, ptr: u64) -> std::result::Result<u128, String> {
        Ok(u128::from_le_bytes(
            cx.read(ptr, 16)?.try_into().expect("16 bytes"),
        ))
    }

    fn sender(&mut self) -> std::result::Result<(Address, &mut World<'a>), String> {
        let world = self.world()?;
        let sender = world.sender.ok_or("no transaction sender here")?;
        Ok((sender, world))
    }

    fn handle(&mut self, cx: &mut Ctx<'_>) -> std::result::Result<Flow, String> {
        use api::nr;
        match cx.call() {
            nr::EXIT => {
                self.exit = Some(cx.arg(0));
                return Ok(Flow::Halt);
            }
            nr::INPUT_LEN => cx.set_ret(self.input.len() as u64),
            nr::INPUT_READ => {
                let len = cx.arg(1).min(self.input.len() as u64) as usize;
                cx.write(cx.arg(0), &self.input[..len])?;
                cx.set_ret(len as u64);
            }
            nr::OUTPUT_WRITE => {
                if cx.arg(1) > MAX_OUTPUT {
                    return Err("runtime output too large".into());
                }
                self.output = cx.read(cx.arg(0), cx.arg(1))?.to_vec();
            }
            nr::BALANCE => {
                let who = Self::address(cx, cx.arg(0))?;
                let balance = self.ledger()?.balance(who);
                cx.write(cx.arg(1), &balance.to_le_bytes())?;
            }
            nr::NONCE => {
                let who = Self::address(cx, cx.arg(0))?;
                cx.set_ret(self.ledger()?.nonce(who));
            }
            nr::ISSUED => {
                let issued = self.ledger()?.issued();
                cx.write(cx.arg(0), &issued.to_le_bytes())?;
            }
            nr::NETWORK => {
                let network = match &self.env {
                    Env::Bare => return Err("no chain state here".into()),
                    Env::Read { network, .. } => *network,
                    Env::Write(world) => world.network,
                };
                cx.set_ret(network.id().into());
            }
            nr::SET_BALANCE => {
                self.count_write()?;
                let who = Self::address(cx, cx.arg(0))?;
                let new = Self::u128_at(cx, cx.arg(1))?;
                let world = self.world()?;
                let old = world.ledger.balance(who);
                world.ledger.set_balance(who, new);
                self.undo.push(Undo::Balance(who, old));
                let overflow = || "runtime moved more coins than exist".to_string();
                if new >= old {
                    self.raised = self.raised.checked_add(new - old).ok_or_else(overflow)?;
                } else {
                    self.lowered = self.lowered.checked_add(old - new).ok_or_else(overflow)?;
                }
            }
            nr::SET_NONCE => {
                self.count_write()?;
                let who = Self::address(cx, cx.arg(0))?;
                let world = self.world()?;
                let old = world.ledger.nonce(who);
                world.ledger.set_nonce(who, cx.arg(1));
                self.undo.push(Undo::Nonce(who, old));
            }
            nr::SET_ISSUED => {
                self.count_write()?;
                let new = Self::u128_at(cx, cx.arg(0))?;
                let world = self.world()?;
                let old = world.ledger.issued();
                world.ledger.set_issued(new);
                self.undo.push(Undo::Issued(old));
            }
            nr::CALL => {
                let raw: [u8; api::CallArgs::LEN] = cx
                    .read(cx.arg(0), api::CallArgs::LEN as u64)?
                    .try_into()
                    .expect("length");
                let args = api::CallArgs::from_bytes(&raw);
                let input = cx.read(args.input_ptr, args.input_len)?.to_vec();
                // No sender (END_BLOCK): refuse before the savepoint
                // commits anything (QW-27).
                self.sender()?;
                self.savepoint()?;
                let (sender, world) = self.sender()?;
                let value: Vec<(Asset, u128)> = if args.with_value {
                    vec![(Asset::NATIVE, args.value)]
                } else {
                    Vec::new()
                };
                let outcome = match world.contracts.call_tx(
                    world.ledger,
                    Address(args.contract),
                    sender,
                    &value,
                    world.slot,
                    args.gas.min(MAX_TX_GAS),
                    &input,
                ) {
                    Ok(done) => match done.result {
                        Ok(_) => TxOutcome::Ok {
                            gas_used: done.gas_used,
                            events: done.events,
                            emitters: done.emitters,
                        },
                        Err(error) => TxOutcome::Failed {
                            reason: error.to_string(),
                            gas_used: done.gas_used,
                        },
                    },
                    Err(error) => TxOutcome::Failed {
                        reason: error.to_string(),
                        gas_used: 0,
                    },
                };
                self.finish_effect(cx, outcome)?;
            }
            nr::DEPLOY => {
                let raw: [u8; api::DeployArgs::LEN] = cx
                    .read(cx.arg(0), api::DeployArgs::LEN as u64)?
                    .try_into()
                    .expect("length");
                let args = api::DeployArgs::from_bytes(&raw);
                let code = cx.read(args.code_ptr, args.code_len)?.to_vec();
                let init = cx.read(args.init_ptr, args.init_len)?.to_vec();
                // No sender (END_BLOCK): refuse before the savepoint
                // commits anything (QW-27).
                self.sender()?;
                self.savepoint()?;
                let (sender, world) = self.sender()?;
                let outcome = match world.contracts.deploy_program_tx(
                    world.vm,
                    world.ledger,
                    sender,
                    args.salt,
                    &code,
                    &init,
                    &[],
                    world.slot,
                    args.gas.min(MAX_TX_GAS),
                ) {
                    Ok(done) => TxOutcome::Deployed {
                        contract: done.address,
                        gas_used: done.gas_used,
                        events: done.events,
                        emitters: done.emitters,
                    },
                    Err(error) => {
                        let gas_used = match &error {
                            Error::InitFailed { gas_used, .. } => *gas_used,
                            _ => 0,
                        };
                        TxOutcome::Failed {
                            reason: error.to_string(),
                            gas_used,
                        }
                    }
                };
                self.finish_effect(cx, outcome)?;
            }
            nr::LEAVE => {
                // No sender (END_BLOCK): refuse before the savepoint
                // commits anything (QW-27).
                self.sender()?;
                self.savepoint()?;
                let (sender, world) = self.sender()?;
                let outcome = match world.seats.request_exit(sender, world.slot) {
                    Ok(leaves_at) => TxOutcome::Leaving { leaves_at },
                    Err(error) => TxOutcome::Failed {
                        reason: error.to_string(),
                        gas_used: 0,
                    },
                };
                self.finish_effect(cx, outcome)?;
            }
            other => return Err(format!("unknown runtime call {other}")),
        }
        Ok(Flow::Continue)
    }

    /// Records what a savepoint call did and answers the runtime:
    /// `a0` = 0 if it worked, `a1` = gas used (or the leave slot).
    fn finish_effect(
        &mut self,
        cx: &mut Ctx<'_>,
        outcome: TxOutcome,
    ) -> std::result::Result<(), String> {
        let (failed, second) = match &outcome {
            TxOutcome::Ok { gas_used, .. } | TxOutcome::Deployed { gas_used, .. } => (0, *gas_used),
            TxOutcome::Leaving { leaves_at } => (0, *leaves_at),
            TxOutcome::Failed { gas_used, .. } => (1, *gas_used),
            _ => (0, 0),
        };
        // The call itself is part of the new savepoint: it stands.
        self.issued_at_savepoint = self.ledger()?.issued();
        self.effect = Some(outcome);
        cx.set_ret(failed);
        cx.set_ret2(second);
        Ok(())
    }
}

impl qwill_rv::Host for Host<'_> {
    fn ecall(&mut self, cx: &mut Ctx<'_>) -> std::result::Result<Flow, String> {
        self.handle(cx)
    }
}

// ── Forkless upgrades ───────────────────────────────────────────────────

/// A runtime waiting for votes or for its epoch.
#[derive(Debug, Clone)]
pub struct Proposal {
    pub runtime: Runtime,
    pub proposer: Address,
    pub proposed_at: u64,
    pub approvals: BTreeSet<Address>,
    /// Set once more than two thirds of the voting seats approved: the first
    /// slot the new runtime runs.
    pub activates_at: Option<u64>,
}

/// A runtime that took over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activation {
    pub slot: u64,
    pub hash: Hash,
    pub version: u32,
}

/// The upgrade vote. One proposal at a time: proposed by a seat holder,
/// approved by more than two thirds of the validators voting, run from the
/// start of an epoch at least `UPGRADE_DELAY_EPOCHS` later. An unapproved
/// proposal lapses after `UPGRADE_VOTE_EPOCHS`, and its proposer then waits
/// as long again before it may propose another (QW-19).
#[derive(Debug, Default, Clone)]
pub struct Upgrades {
    open: Option<Proposal>,
    history: Vec<Activation>,
    /// Proposers whose proposal lapsed, and the first slot they may propose
    /// again: one validator cannot keep the single slot occupied.
    cooling: BTreeMap<Address, u64>,
}

impl Upgrades {
    /// Writes the vote into a snapshot (`snapshot.rs`).
    pub(crate) fn snapshot_write(&self, mut put: Put) -> Put {
        match &self.open {
            Some(p) => {
                put = put
                    .byte(1)
                    .bytes(p.runtime.code())
                    .address(p.proposer)
                    .u64(p.proposed_at)
                    .u32(p.approvals.len() as u32);
                for who in &p.approvals {
                    put = put.address(*who);
                }
                put = crate::seats::put_opt(put, p.activates_at);
            }
            None => put = put.byte(0),
        }
        put = put.u64(self.history.len() as u64);
        for a in &self.history {
            put = put.u64(a.slot).raw(&a.hash).u32(a.version);
        }
        put = put.u64(self.cooling.len() as u64);
        for (who, until) in &self.cooling {
            put = put.address(*who).u64(*until);
        }
        put
    }

    /// Reads what `snapshot_write` wrote. A proposed runtime is loaded (and
    /// so checked) again.
    pub(crate) fn snapshot_read(reader: &mut Reader) -> Result<Self> {
        let open = match reader.byte("open proposal")? {
            0 => None,
            1 => {
                let runtime = Runtime::load(&reader.bytes("proposed runtime")?)?;
                let proposer = reader.address("proposer")?;
                let proposed_at = reader.u64("proposal slot")?;
                let count = reader.u32("number of approvals")?;
                let mut approvals = BTreeSet::new();
                for _ in 0..count {
                    approvals.insert(reader.address("approval")?);
                }
                Some(Proposal {
                    runtime,
                    proposer,
                    proposed_at,
                    approvals,
                    activates_at: crate::seats::read_opt(reader, "activation slot")?,
                })
            }
            _ => return Err(Error::Malformed("open proposal")),
        };
        let count = reader.u64("number of activations")?;
        let mut history = Vec::new();
        for _ in 0..count {
            history.push(Activation {
                slot: reader.u64("activation slot")?,
                hash: reader.take_array::<32>("runtime hash")?,
                version: reader.u32("runtime version")?,
            });
        }
        let count = reader.u64("number of cooling proposers")?;
        let mut cooling = BTreeMap::new();
        for _ in 0..count {
            let who = reader.address("cooling proposer")?;
            cooling.insert(who, reader.u64("cooling until")?);
        }
        Ok(Self {
            open,
            history,
            cooling,
        })
    }

    /// State-root leaves: the open proposal, every activation, and every
    /// proposer cooling off.
    pub(crate) fn state_leaves(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut out = Vec::new();
        if let Some(p) = &self.open {
            let mut v = p.runtime.hash().to_vec();
            v.extend_from_slice(&p.runtime.version().to_be_bytes());
            v.extend_from_slice(&p.proposer.0);
            v.extend_from_slice(&p.proposed_at.to_be_bytes());
            match p.activates_at {
                Some(at) => {
                    v.push(1);
                    v.extend_from_slice(&at.to_be_bytes());
                }
                None => v.push(0),
            }
            for who in &p.approvals {
                v.extend_from_slice(&who.0);
            }
            out.push((b"open".to_vec(), v));
        }
        for (i, a) in self.history.iter().enumerate() {
            let mut v = a.slot.to_be_bytes().to_vec();
            v.extend_from_slice(&a.hash);
            v.extend_from_slice(&a.version.to_be_bytes());
            out.push(([&b"past/"[..], &(i as u64).to_be_bytes()].concat(), v));
        }
        for (who, until) in &self.cooling {
            out.push((
                [&b"rest/"[..], &who.0].concat(),
                until.to_be_bytes().to_vec(),
            ));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    pub fn open(&self) -> Option<&Proposal> {
        self.open.as_ref()
    }

    /// Every runtime that took over, oldest first (genesis not included).
    pub fn history(&self) -> &[Activation] {
        &self.history
    }

    /// Drops a proposal that ran out of time without enough approvals.
    pub(crate) fn expire(&mut self, slot: u64) {
        if let Some(open) = &self.open {
            let deadline = open
                .proposed_at
                .saturating_add(UPGRADE_VOTE_EPOCHS * SLOTS_PER_EPOCH);
            if open.activates_at.is_none() && slot >= deadline {
                let wait = UPGRADE_VOTE_EPOCHS * SLOTS_PER_EPOCH;
                self.cooling
                    .insert(open.proposer, deadline.saturating_add(wait));
                self.open = None;
            }
        }
        self.cooling.retain(|_, until| slot < *until);
    }

    /// A validator proposes `code`. The node calls this itself, never the
    /// runtime, so a broken runtime can always be replaced (QW-03). Only
    /// validators with a live vote key at `slot` take part (QW-01).
    pub(crate) fn propose(
        &mut self,
        who: Address,
        code: &[u8],
        current: u32,
        voters: &BTreeSet<Address>,
        slot: u64,
        network: Network,
    ) -> Result<TxOutcome> {
        let refused = |why: &str| Err(Error::UpgradeRefused(why.into()));
        self.expire(slot);
        if !voters.contains(&who) {
            return refused("only a validator with a live vote key can propose a runtime");
        }
        if self.open.is_some() {
            return refused("a runtime proposal is already open");
        }
        if let Some(until) = self.cooling.get(&who) {
            return Err(Error::UpgradeRefused(format!(
                "your last proposal lapsed unapproved; you may propose again from slot {until}"
            )));
        }
        let runtime = Runtime::load(code)?;
        if runtime.version() <= current {
            return Err(Error::UpgradeRefused(format!(
                "runtime version {} is not newer than {current}",
                runtime.version()
            )));
        }
        runtime.smoke_test(network)?;
        let (hash, version) = (runtime.hash(), runtime.version());
        self.open = Some(Proposal {
            runtime,
            proposer: who,
            proposed_at: slot,
            approvals: BTreeSet::from([who]),
            activates_at: None,
        });
        let (approvals, needed, activates_at) = self.tally(voters, slot);
        Ok(TxOutcome::Proposed {
            hash,
            version,
            approvals,
            needed,
            activates_at,
        })
    }

    /// A validator approves the open proposal.
    pub(crate) fn approve(
        &mut self,
        who: Address,
        hash: Hash,
        voters: &BTreeSet<Address>,
        slot: u64,
    ) -> Result<TxOutcome> {
        let refused = |why: &str| Err(Error::UpgradeRefused(why.into()));
        self.expire(slot);
        if !voters.contains(&who) {
            return refused("only a validator with a live vote key can approve a runtime");
        }
        let Some(open) = self.open.as_mut().filter(|p| p.runtime.hash() == hash) else {
            return refused("no open runtime proposal has that hash");
        };
        if open.activates_at.is_some() {
            return refused("that runtime is already approved");
        }
        open.approvals.insert(who);
        let (approvals, needed, activates_at) = self.tally(voters, slot);
        Ok(TxOutcome::Approved {
            hash,
            approvals,
            needed,
            activates_at,
        })
    }

    /// Counts approvals from validators voting at `slot`; schedules the
    /// runtime once more than two thirds of them approve.
    /// `(approvals, needed, activates_at)`.
    fn tally(&mut self, voters: &BTreeSet<Address>, slot: u64) -> (usize, usize, Option<u64>) {
        let Some(open) = self.open.as_mut() else {
            return (0, 0, None);
        };
        let needed = voters.len() * 2 / 3 + 1;
        let approvals = open.approvals.intersection(voters).count();
        if approvals >= needed && open.activates_at.is_none() {
            open.activates_at =
                Some(next_epoch_start(slot) + UPGRADE_DELAY_EPOCHS * SLOTS_PER_EPOCH);
        }
        (approvals, needed, open.activates_at)
    }

    /// The approved runtime, once its slot has come.
    pub(crate) fn due(&mut self, slot: u64) -> Option<Runtime> {
        let ready = self
            .open
            .as_ref()
            .and_then(|p| p.activates_at)
            .is_some_and(|at| slot >= at);
        if !ready {
            return None;
        }
        let runtime = self.open.take()?.runtime;
        self.history.push(Activation {
            slot,
            hash: runtime.hash(),
            version: runtime.version(),
        });
        Some(runtime)
    }
}

#[cfg(test)]
mod limits_tests {
    use super::*;

    /// The real runtime pays a full validator set within one call's gas and
    /// write limits (QW-15 lowered both).
    #[test]
    fn qw15_end_block_pays_a_full_validator_set_within_the_limits() {
        let runtime = Runtime::genesis();
        let mut ledger = Ledger::default();
        let voters: Vec<[u8; 20]> = (0..crate::settings::MAX_SEATS)
            .map(|i| {
                let mut a = [0x10; 20];
                a[..8].copy_from_slice(&(i as u64).to_le_bytes());
                a
            })
            .collect();
        // Fees to share, so every voter also gets a fee transfer.
        ledger.mint(crate::fees::FEE_POOL, 1_000_000_000).unwrap();
        let (mut contracts, vm, mut seats) = (Registry::default(), Vm::new(), Seats::default());
        let block = api::EndBlock {
            slot: 1,
            seats: crate::settings::MAX_SEATS as u32,
            proposer: voters[0],
            txs_served: crate::settings::MAX_TXS_PER_BLOCK as u64,
            voters: voters.clone(),
        };
        let world = World {
            ledger: &mut ledger,
            contracts: &mut contracts,
            vm: &vm,
            seats: &mut seats,
            network: Network::Mainnet,
            slot: 1,
            sender: None,
        };
        runtime
            .end_block(world, &block)
            .expect("a full set is paid");
        assert!(voters.iter().all(|v| ledger.balance(Address(*v)) > 0));
    }
}
