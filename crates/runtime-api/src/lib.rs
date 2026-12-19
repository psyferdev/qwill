//! `qwill-runtime-api`: the contract between a Qwill node and its runtime.
//!
//! The **runtime** is the chain's rules for moving value: what a transaction
//! costs, whether its sender can pay, how a transfer moves coins, and how a
//! block's reward and fees are shared. It is an RV64IM program kept in chain
//! state, so the rules can change by an on-chain vote with no node upgrade
//! (a *forkless upgrade*, see `docs/decisions/0002-runtime.md`).
//!
//! The **node** keeps everything the runtime must not be able to break:
//! consensus (blocks, votes, seats, finality), signature checks, the contract
//! VM, and the upgrade vote itself. It runs the runtime on `qwill-rv` and
//! answers its `ecall`s with the services below.
//!
//! ```text
//!   node                                   runtime (RV64IM, on chain)
//!   ────                                   ──────────────────────────
//!   CHECK  sender, body           ──▶      can it pay?          ──▶ status
//!   APPLY  slot, sender, nonce, body ─▶    nonce, fee, transfer,
//!                                          or ask the node to run
//!                                          a call / deploy / leave ──▶ outcome
//!   END_BLOCK slot, seats, voters ──▶      reward + fee shares  ──▶ payouts
//!          ◀── ecalls: BALANCE, SET_BALANCE, NONCE, ISSUED, CALL, DEPLOY ...
//! ```
//!
//! Every message is little-endian, built with [`Writer`] and read with
//! [`Reader`]. Call numbers and methods are append-only: never renumber.

#![no_std]

extern crate alloc;

use alloc::vec::Vec;

/// What the runtime says it is (`method::VERSION`). An upgrade must keep the
/// name and raise the version.
pub const SPEC_NAME: &[u8] = b"qwill-runtime";

/// The runtime's whole address space, and its stack (at the top, with an
/// unmapped guard page below it).
pub const MEMORY: u64 = 2 << 20;
pub const STACK_SIZE: u64 = 64 * 1024;
/// The unmapped page between heap and stack.
pub const STACK_GUARD: u64 = 4096;
/// Most instructions one runtime call may run. A runtime that needs more is
/// broken; the node treats running out as a failed call.
///
/// The real runtime's heaviest call (`END_BLOCK`) uses under 20,000 with a
/// few seats, and grows with the seats it pays. 2M leaves room for 100 seats
/// many times over, while 65 calls a block stay well inside a slot (QW-15;
/// it was 50M, about 36 s of work per block).
pub const GAS_LIMIT: u64 = 2_000_000;

/// The `ecall`s the node answers. `a7` is the number, `a0..a6` the
/// arguments, `a0` (and for some `a1`) the result. Addresses are 20 bytes and
/// amounts are 16-byte little-endian `u128`s in the runtime's memory.
pub mod nr {
    /// End the call: code 0 is success.
    pub const EXIT: u64 = 0;
    pub const INPUT_LEN: u64 = 3;
    pub const INPUT_READ: u64 = 4;
    pub const OUTPUT_WRITE: u64 = 5;
    /// `(who, out)`: writes `who`'s balance (16 bytes) at `out`.
    pub const BALANCE: u64 = 100;
    /// `(who, amount)`: sets `who`'s balance to the 16 bytes at `amount`.
    pub const SET_BALANCE: u64 = 101;
    /// `(who)` → the account's next transaction number.
    pub const NONCE: u64 = 102;
    /// `(who, nonce)`.
    pub const SET_NONCE: u64 = 103;
    /// `(out)`: total coins ever created (16 bytes).
    pub const ISSUED: u64 = 104;
    /// `(amount)`.
    pub const SET_ISSUED: u64 = 105;
    /// `(args)`: run a contract call as the transaction's sender (a
    /// [`super::CallArgs`] in memory). `a0` = 0 or the error's code, `a1` =
    /// gas used.
    pub const CALL: u64 = 106;
    /// `(args)`: deploy a contract as the sender ([`super::DeployArgs`]).
    /// `a0` = 0 or 1 (failed), `a1` = gas used.
    pub const DEPLOY: u64 = 107;
    /// `()`: the sender asks to leave its seat. `a0` = 0 or 1 (refused),
    /// `a1` = the slot it stops voting.
    pub const LEAVE: u64 = 108;
    /// `()` → the network id (1 testnet, 2 mainnet).
    pub const NETWORK: u64 = 109;
    // 110 and 111 are retired: runtime upgrades are handled by the node
    // alone, so a broken runtime can't block its own replacement. Never
    // reuse them.
}

/// What the node asks the runtime to do: the first byte of its input.
pub mod method {
    /// `()` → [`super::Version`].
    pub const VERSION: u8 = 0;
    /// [`super::Check`] → [`super::Verdict`]: could this sender pay for this?
    pub const CHECK: u8 = 1;
    /// [`super::Apply`] → [`super::Applied`]: run one transaction.
    pub const APPLY: u8 = 2;
    /// [`super::EndBlock`] → [`super::Payouts`]: create and share the reward.
    pub const END_BLOCK: u8 = 3;
    /// `max_fee_per_gas` (u128), then `body` → `u128`: the most this body
    /// can cost at that price.
    pub const FEE_CAP: u8 = 4;
    /// [`super::ParamsAt`] → [`super::Params`]: the numbers, for display.
    pub const PARAMS: u8 = 5;
}

/// Why the runtime refuses a transaction before it costs anything.
pub mod status {
    pub const OK: u8 = 0;
    /// `a` = the nonce expected, `b` = the one given.
    pub const BAD_NONCE: u8 = 1;
    /// `a` = what the sender has, `b` = the most the fee can be.
    pub const CANNOT_PAY_FEE: u8 = 2;
    /// `a` = what the sender has, `b` = the fee plus the coins it sends.
    pub const INSUFFICIENT_FUNDS: u8 = 3;
    /// The runtime does not know this kind of transaction.
    pub const UNKNOWN_KIND: u8 = 4;
    /// `a` = the block's base fee per gas, `b` = the most the sender would
    /// pay per gas: it waits until the base fee comes down.
    pub const FEE_TOO_LOW: u8 = 5;
}

/// What happened to a transaction that ran.
pub mod outcome {
    /// A transfer moved coins.
    pub const MOVED: u8 = 1;
    /// A contract call succeeded.
    pub const OK: u8 = 2;
    /// It ran, paid, and failed: see `Applied::{a, b}` or the node's record.
    pub const FAILED: u8 = 3;
    /// Refused before it cost anything: `Applied::status` says why.
    pub const REJECTED: u8 = 4;
    /// A leave request was accepted: `Applied::leaves_at`.
    pub const LEAVING: u8 = 5;
    /// A contract was deployed.
    pub const DEPLOYED: u8 = 6;
    // 7 and 8 are retired with the governance calls above.
}

/// Transaction body kinds (`Body::encode` in the chain crate).
pub mod kind {
    pub const TRANSFER: u8 = 0;
    pub const CALL: u8 = 1;
    pub const LEAVE: u8 = 2;
    pub const DEPLOY: u8 = 3;
    pub const CALL_WITH: u8 = 4;
    pub const PROPOSE_RUNTIME: u8 = 5;
    pub const APPROVE_RUNTIME: u8 = 6;
}

/// The address a slot's fees wait in. Nobody holds a key for it.
pub const FEE_POOL: [u8; 20] = [0xFE; 20];

// ── Encoding ────────────────────────────────────────────────────────────

/// Builds a little-endian message.
#[derive(Default)]
pub struct Writer(Vec<u8>);

impl Writer {
    pub fn new() -> Self {
        Self(Vec::new())
    }
    pub fn u8(mut self, v: u8) -> Self {
        self.0.push(v);
        self
    }
    pub fn u32(mut self, v: u32) -> Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn u64(mut self, v: u64) -> Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn u128(mut self, v: u128) -> Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn raw(mut self, v: &[u8]) -> Self {
        self.0.extend_from_slice(v);
        self
    }
    /// A `u32` length, then the bytes.
    pub fn bytes(self, v: &[u8]) -> Self {
        self.u32(v.len() as u32).raw(v)
    }
    pub fn finish(self) -> Vec<u8> {
        self.0
    }
}

/// Reads a little-endian message. Every read is checked; `None` means the
/// message was cut short.
pub struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }
    pub fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.bytes.len() < n {
            return None;
        }
        let (head, rest) = self.bytes.split_at(n);
        self.bytes = rest;
        Some(head)
    }
    pub fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    pub fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    pub fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    pub fn u128(&mut self) -> Option<u128> {
        Some(u128::from_le_bytes(self.take(16)?.try_into().ok()?))
    }
    pub fn address(&mut self) -> Option<[u8; 20]> {
        self.take(20)?.try_into().ok()
    }
    pub fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    /// Whatever is left.
    pub fn rest(&mut self) -> &'a [u8] {
        core::mem::take(&mut self.bytes)
    }
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

// ── Messages ────────────────────────────────────────────────────────────

/// The runtime's answer to `VERSION`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub spec_version: u32,
    pub name: Vec<u8>,
}

impl Version {
    pub fn encode(&self) -> Vec<u8> {
        Writer::new()
            .u32(self.spec_version)
            .bytes(&self.name)
            .finish()
    }
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader::new(bytes);
        let spec_version = r.u32()?;
        let name = r.bytes()?.to_vec();
        Some(Self { spec_version, name })
    }
}

/// Prices per gas for one transaction (all in smallest units).
///
/// A transaction is charged in gas units (`FEE_BASE` is a fixed number of
/// them, a deploy adds some per code byte) at `min(max_fee, base_fee + tip)`
/// per unit. It may run only if `max_fee >= base_fee`. The base fee moves
/// with demand, block by block (the node keeps it); a transaction signed
/// without prices offers the floor price and no tip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Price {
    /// The block's base fee per gas.
    pub base_fee: u128,
    /// The most the sender pays per gas, tip included.
    pub max_fee: u128,
    /// What the sender offers the proposer per gas on top of the base fee.
    pub tip: u128,
}

impl Price {
    fn write(&self, w: Writer) -> Writer {
        w.u128(self.base_fee).u128(self.max_fee).u128(self.tip)
    }
    fn read(r: &mut Reader<'_>) -> Option<Self> {
        Some(Self {
            base_fee: r.u128()?,
            max_fee: r.u128()?,
            tip: r.u128()?,
        })
    }
}

/// `CHECK`: could `sender` pay for `body` right now, at `price`?
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check<'a> {
    pub sender: [u8; 20],
    pub price: Price,
    pub body: &'a [u8],
}

impl<'a> Check<'a> {
    pub fn encode(&self) -> Vec<u8> {
        self.price
            .write(Writer::new().u8(method::CHECK).raw(&self.sender))
            .bytes(self.body)
            .finish()
    }
    /// Reads what follows the method byte.
    pub fn decode(r: &mut Reader<'a>) -> Option<Self> {
        Some(Self {
            sender: r.address()?,
            price: Price::read(r)?,
            body: r.bytes()?,
        })
    }
}

/// The answer to `CHECK`: a `status` and, for a refusal, two numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Verdict {
    pub status: u8,
    pub a: u128,
    pub b: u128,
}

impl Verdict {
    pub fn encode(&self) -> Vec<u8> {
        Writer::new()
            .u8(self.status)
            .u128(self.a)
            .u128(self.b)
            .finish()
    }
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader::new(bytes);
        Some(Self {
            status: r.u8()?,
            a: r.u128()?,
            b: r.u128()?,
        })
    }
}

/// `APPLY`: run one signed transaction whose signature the node checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Apply<'a> {
    pub slot: u64,
    pub sender: [u8; 20],
    pub nonce: u64,
    /// Who made the block: tips go to it.
    pub proposer: [u8; 20],
    pub price: Price,
    pub body: &'a [u8],
}

impl<'a> Apply<'a> {
    pub fn encode(&self) -> Vec<u8> {
        self.price
            .write(
                Writer::new()
                    .u8(method::APPLY)
                    .u64(self.slot)
                    .raw(&self.sender)
                    .u64(self.nonce)
                    .raw(&self.proposer),
            )
            .bytes(self.body)
            .finish()
    }
    pub fn decode(r: &mut Reader<'a>) -> Option<Self> {
        Some(Self {
            slot: r.u64()?,
            sender: r.address()?,
            nonce: r.u64()?,
            proposer: r.address()?,
            price: Price::read(r)?,
            body: r.bytes()?,
        })
    }
}

/// The answer to `APPLY`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Applied {
    /// One of [`outcome`].
    pub outcome: u8,
    /// For `REJECTED`: one of [`status`].
    pub status: u8,
    /// Two numbers that explain a refusal or failure (see [`status`]).
    pub a: u128,
    pub b: u128,
    /// What it paid (smallest units).
    pub fee: u128,
    pub gas_used: u64,
    /// For `LEAVING`: the slot the seat stops voting.
    pub leaves_at: u64,
    /// The part of `fee` destroyed (the base fee above the floor).
    pub burned: u128,
    /// The part of `fee` paid to the proposer.
    pub tipped: u128,
}

impl Applied {
    pub fn encode(&self) -> Vec<u8> {
        Writer::new()
            .u8(self.outcome)
            .u8(self.status)
            .u128(self.a)
            .u128(self.b)
            .u128(self.fee)
            .u64(self.gas_used)
            .u64(self.leaves_at)
            .u128(self.burned)
            .u128(self.tipped)
            .finish()
    }
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader::new(bytes);
        Some(Self {
            outcome: r.u8()?,
            status: r.u8()?,
            a: r.u128()?,
            b: r.u128()?,
            fee: r.u128()?,
            gas_used: r.u64()?,
            leaves_at: r.u64()?,
            burned: r.u128()?,
            tipped: r.u128()?,
        })
    }
}

/// `END_BLOCK`: a final block at `slot`, with `seats` seats that could vote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndBlock {
    pub slot: u64,
    pub seats: u32,
    pub proposer: [u8; 20],
    /// Transactions that ran successfully (they earn the proposer points).
    pub txs_served: u64,
    /// The validators whose votes counted, in any order.
    pub voters: Vec<[u8; 20]>,
}

impl EndBlock {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new()
            .u8(method::END_BLOCK)
            .u64(self.slot)
            .u32(self.seats)
            .raw(&self.proposer)
            .u64(self.txs_served)
            .u32(self.voters.len() as u32);
        for v in &self.voters {
            w = w.raw(v);
        }
        w.finish()
    }
    pub fn decode(r: &mut Reader<'_>) -> Option<Self> {
        let slot = r.u64()?;
        let seats = r.u32()?;
        let proposer = r.address()?;
        let txs_served = r.u64()?;
        let n = r.u32()? as usize;
        let mut voters = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            voters.push(r.address()?);
        }
        Some(Self {
            slot,
            seats,
            proposer,
            txs_served,
            voters,
        })
    }
}

/// One validator's pay for a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Payout {
    pub who: [u8; 20],
    pub points: u64,
    /// Newly created coins.
    pub amount: u128,
    /// Its share of the block's fees.
    pub fees: u128,
}

/// The answer to `END_BLOCK`, in address order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Payouts(pub Vec<Payout>);

impl Payouts {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new().u32(self.0.len() as u32);
        for p in &self.0 {
            w = w.raw(&p.who).u64(p.points).u128(p.amount).u128(p.fees);
        }
        w.finish()
    }
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader::new(bytes);
        let n = r.u32()? as usize;
        let mut out = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            out.push(Payout {
                who: r.address()?,
                points: r.u64()?,
                amount: r.u128()?,
                fees: r.u128()?,
            });
        }
        Some(Self(out))
    }
}

/// `PARAMS`: the numbers as they stand at `slot` with `seats` seats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParamsAt {
    pub slot: u64,
    pub seats: u32,
}

impl ParamsAt {
    pub fn encode(&self) -> Vec<u8> {
        Writer::new()
            .u8(method::PARAMS)
            .u64(self.slot)
            .u32(self.seats)
            .finish()
    }
    pub fn decode(r: &mut Reader<'_>) -> Option<Self> {
        Some(Self {
            slot: r.u64()?,
            seats: r.u32()?,
        })
    }
}

/// The answer to `PARAMS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Params {
    pub fee_base: u128,
    pub fee_per_gas: u128,
    pub fee_per_deploy_byte: u128,
    pub reward_per_seat: u128,
    pub reward_pool: u128,
    /// Slots between halvings; 0 means never.
    pub halving_slots: u64,
}

impl Params {
    pub fn encode(&self) -> Vec<u8> {
        Writer::new()
            .u128(self.fee_base)
            .u128(self.fee_per_gas)
            .u128(self.fee_per_deploy_byte)
            .u128(self.reward_per_seat)
            .u128(self.reward_pool)
            .u64(self.halving_slots)
            .finish()
    }
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader::new(bytes);
        Some(Self {
            fee_base: r.u128()?,
            fee_per_gas: r.u128()?,
            fee_per_deploy_byte: r.u128()?,
            reward_per_seat: r.u128()?,
            reward_pool: r.u128()?,
            halving_slots: r.u64()?,
        })
    }
}

/// `CALL`'s arguments, in the runtime's memory: the contract, the coins sent
/// (native, smallest units; `with_value` says whether the transaction carried
/// any, even zero), the gas limit, and the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallArgs {
    pub contract: [u8; 20],
    pub value: u128,
    pub with_value: bool,
    pub gas: u64,
    pub input_ptr: u64,
    pub input_len: u64,
}

impl CallArgs {
    pub const LEN: usize = 20 + 16 + 8 + 8 + 8 + 8;
    pub fn to_bytes(&self) -> [u8; Self::LEN] {
        let mut out = [0u8; Self::LEN];
        out[..20].copy_from_slice(&self.contract);
        out[20..36].copy_from_slice(&self.value.to_le_bytes());
        out[36..44].copy_from_slice(&u64::from(self.with_value).to_le_bytes());
        out[44..52].copy_from_slice(&self.gas.to_le_bytes());
        out[52..60].copy_from_slice(&self.input_ptr.to_le_bytes());
        out[60..68].copy_from_slice(&self.input_len.to_le_bytes());
        out
    }
    pub fn from_bytes(b: &[u8; Self::LEN]) -> Self {
        let u64_at = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().expect("8"));
        Self {
            contract: b[..20].try_into().expect("20"),
            value: u128::from_le_bytes(b[20..36].try_into().expect("16")),
            with_value: u64_at(36) != 0,
            gas: u64_at(44),
            input_ptr: u64_at(52),
            input_len: u64_at(60),
        }
    }
}

/// `DEPLOY`'s arguments, in the runtime's memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeployArgs {
    pub salt: u64,
    pub gas: u64,
    pub code_ptr: u64,
    pub code_len: u64,
    pub init_ptr: u64,
    pub init_len: u64,
}

impl DeployArgs {
    pub const LEN: usize = 48;
    pub fn to_bytes(&self) -> [u8; Self::LEN] {
        let mut out = [0u8; Self::LEN];
        for (i, v) in [
            self.salt,
            self.gas,
            self.code_ptr,
            self.code_len,
            self.init_ptr,
            self.init_len,
        ]
        .into_iter()
        .enumerate()
        {
            out[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
        }
        out
    }
    pub fn from_bytes(b: &[u8; Self::LEN]) -> Self {
        let w = |i: usize| u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().expect("8"));
        Self {
            salt: w(0),
            gas: w(1),
            code_ptr: w(2),
            code_len: w(3),
            init_ptr: w(4),
            init_len: w(5),
        }
    }
}
