//! Every chain rule you might want to tune, in one place.
//!
//! Dev notes:
//! - These are consensus rules: every node must use the same numbers, so
//!   change them on purpose and for everyone at once.
//! - Devnet-only settings (how many validators, how big a demo key is) live at
//!   the top of `devnet.rs` instead.

// ── Vote-key rotation ───────────────────────────────────────────────────
/// A new vote key may only go live this many slots after the block that
/// announces it. The gap gives everyone time to learn the new key, and lets a
/// validator keep signing with the old one until the switch.
pub const MIN_ACTIVATION_DELAY: u64 = 6;
/// Slots of slack past one epoch for a new seat's first key: it must go live
/// at the next epoch start it can reach, so no seat sits bonded without voting.
pub const JOIN_SLACK: u64 = 16;

/// How far ahead of a validator's own clock a block's time may be before it
/// refuses to vote for it. Clocks on real machines differ by seconds.
pub const MAX_CLOCK_DRIFT_MS: u64 = 15_000;

/// How many keys per account the chain remembers. The newest is the one in
/// use (or about to be); older ones are kept so late votes near a switch can
/// still be checked. Smaller means less state; the chain wants it small.
pub const MAX_KEYS_KEPT: usize = 4;

// ── Finality ────────────────────────────────────────────────────────────
/// A block is final when MORE than this fraction of validators vote for it.
/// Two thirds is the classic Byzantine threshold: with it, two conflicting
/// blocks can never both be final unless over a third of validators cheat.
///
/// **One account, one vote** (decided), however many nodes it runs. Votes are
/// counted by account, never by money. When staking arrives, stake is a bond
/// that can be slashed, and it buys a seat; it does not buy extra weight. Keep
/// it that way: weighting by stake would let the richest validators decide
/// finality.
pub const QUORUM_NUM: usize = 2;
pub const QUORUM_DEN: usize = 3;

// ── Blocks ──────────────────────────────────────────────────────────────
/// Most transactions one block may carry (each is a signature to check).
pub const MAX_TXS_PER_BLOCK: usize = 64;
/// Most gas one transaction may ask for: room for a call tree of contracts.
pub const MAX_TX_GAS: u64 = 5_000_000;
/// Most gas all of a block's transactions may ask for together. Counted by
/// what they ask for (their gas limits), so a block's size is known before
/// anything runs.
pub const BLOCK_GAS_LIMIT: u64 = 20_000_000;

// ── Seats ───────────────────────────────────────────────────────────────
/// TESTNET: coins each seat locks while it holds its place (200 QWL). Every seat locks
/// the same amount, which is what keeps one validator one vote fair: nobody can
/// buy a heavier vote, only more seats. Devnet-sized on purpose: one faucet
/// tap pays for a seat. Mainnet's bond is `MAINNET_SEAT_BOND`; the chain reads
/// the one for its network from `Params` (`network.rs`).
pub const SEAT_BOND: u128 = 200 * COIN_UNIT;
/// Most seats that can vote at once. A seat stops counting from the slot it
/// stops voting, even while its bond is still unbonding.
pub const MAX_SEATS: usize = 100;
/// Fewest seats that must stay. A seat may not leave if that would drop the
/// validator set below this; 4 is the smallest set that survives one silent
/// validator (more than two thirds of 4 is 3).
pub const MIN_SEATS: usize = 4;
/// How long a bond stays locked after its seat stops voting, in days. This is
/// the window in which evidence of misbehaviour can still take part of it
/// (see `slashing.rs`).
pub const UNBOND_DAYS: u64 = 3;
/// The slot time the chain aims for, in seconds. The chain never reads a
/// clock, so this does nothing at run time: it only turns days into slots
/// (`UNBOND_EPOCHS`) and into the times the front end shows. Change it if you
/// change how fast slots should come.
pub const SLOT_SECONDS: u64 = 4;
/// `UNBOND_DAYS` as whole epochs, rounded up: 3 days at 4 s slots is 25
/// epochs of 2,664 slots (a little over 3 days). A devnet can use a shorter one (`Config::unbond_epochs`,
/// `qwill devnet --unbond-epochs`) so a leave can be watched; `0` releases the
/// bond with the last block the seat voted in.
pub const UNBOND_EPOCHS: u64 = (UNBOND_DAYS * 86_400).div_ceil(SLOT_SECONDS * SLOTS_PER_EPOCH);

// ── Slashing ────────────────────────────────────────────────────────────
// What double voting costs. See `slashing.rs`.
/// Percent of a seat's bond taken when it signs two different things for the
/// same slot. A vote key cannot do this by itself (it signs once per slot), so
/// it takes a copied key or a bug: a mistake should hurt, not ruin.
pub const SLASH_DOUBLE_SIGN_PERCENT: u64 = 10;
/// Percent taken instead when more than a third of the seats are caught
/// within one unbonding window. That many together is an attack, not an accident,
/// and it is the only way to break finality, so it costs the whole bond.
pub const SLASH_CORRELATED_PERCENT: u64 = 100;
/// Percent of a double-vote slash paid to the proposer of the block that
/// carries the evidence; the rest is burned. Being down earns nothing but is never slashed.
pub const SLASH_FINDER_PERCENT: u64 = 10;

// ── The coin ────────────────────────────────────────────────────────────
/// The chain's one native coin: it pays fees, rewards validators and backs
/// seat bonds. Name and symbol are display only (the chain never reads them),
/// so a fork can rename its coin here and nothing else changes.
pub const COIN_NAME: &str = "Qwill";
pub const COIN_SYMBOL: &str = "QWL";
/// `COIN_UNIT` smallest units make one coin. The chain only ever counts
/// smallest units; wallets, logs and the front end do the dividing.
pub const COIN_DECIMALS: u32 = 6;
pub const COIN_UNIT: u128 = 1_000_000;

// ── Fees (both networks) ────────────────────────────────────────────────
// Fees are paid in the native coin, in smallest units. A transaction pays
// `FEE_BASE`, plus `FEE_PER_GAS` for each unit of gas it used, plus (for a
// deploy) `FEE_PER_DEPLOY_BYTE` for each byte of code it leaves on the chain.
// See `fees.rs` for the rule and the reasoning.
/// What every fee-paying transaction pays, however small it is: 0.001 QWL.
/// This is the floor, and what makes spam cost something.
pub const FEE_BASE: u128 = 1_000;
/// Per unit of gas used: 10 units, so 10,000 gas costs 0.1 QWL.
pub const FEE_PER_GAS: u128 = 10;
/// Per byte of code a deploy stores. Equal to the price of a unit of gas, so
/// one rule to remember: a byte stored costs as much as a step run.
pub const FEE_PER_DEPLOY_BYTE: u128 = 10;

// ── The fee market (`fees.rs`) ──────────────────────────────────────────
/// The lowest the base fee per gas goes: the fixed price before the fee
/// market, so a quiet chain costs what it always did.
pub const BASE_FEE_FLOOR: u128 = FEE_PER_GAS;
/// The highest it goes: 10,000x the floor.
pub const BASE_FEE_CEILING: u128 = FEE_PER_GAS * 10_000;
/// How full a block is meant to be, in parts per million of whichever
/// fills first, its gas or its transaction count. Fuller blocks raise the
/// base fee, emptier ones lower it.
pub const BLOCK_TARGET_PPM: u64 = 500_000;
/// The most the base fee moves per block: 1/8 (12.5%), as Ethereum's.
pub const BASE_FEE_CHANGE_DENOMINATOR: u128 = 8;

// ── Mainnet ─────────────────────────────────────────────────────────────
// Everything above is shared by both networks unless it says TESTNET. These
// are the numbers only mainnet uses. They are PLACEHOLDERS: argue with them
// before anything real depends on them.
/// The initial supply: exactly this many smallest units are created at
/// genesis (100,000,000 QWL). After that, only validator rewards create coins.
pub const MAINNET_SUPPLY: u128 = 100_000_000 * COIN_UNIT;
/// How the initial supply is split at genesis, in percent, by name. The names
/// are labels in the genesis file (`genesis.rs`); the chain only checks the
/// total.
pub const MAINNET_ALLOCATION: [(&str, u128); 4] = [
    ("community", 45),
    ("treasury", 25),
    ("founders", 15),
    ("ecosystem", 15),
];
const _: () = {
    let mut total = 0;
    let mut i = 0;
    while i < MAINNET_ALLOCATION.len() {
        total += MAINNET_ALLOCATION[i].1;
        i += 1;
    }
    assert!(total == 100);
};
/// Slots in a year at the target slot time (`SLOT_SECONDS`): 7,884,000.
pub const SLOTS_PER_YEAR: u64 = 365 * 86_400 / SLOT_SECONDS;
/// What a mainnet seat earns per slot in year one, before any halving:
/// 0.006 QWL. With 100 seats that creates about 4.7 million QWL in year one
/// (4.7% of the initial supply). Every seat earns the same pool share (split
/// by utility), so total creation grows with the number of seats and a seat's
/// pay does not depend on how crowded the validator set is.
pub const MAINNET_REWARD_PER_SEAT: u128 = 6_000;
/// The reward halves every two years and reaches zero in year ~26. After that,
/// validators live on fees.
pub const MAINNET_HALVING_SLOTS: u64 = 2 * SLOTS_PER_YEAR;
/// The mainnet bond is one year of first-year pay: 47,304 QWL, so the
/// first-year yield on a bond is 100%, falling by half every two years.
pub const MAINNET_SEAT_BOND: u128 = MAINNET_REWARD_PER_SEAT * SLOTS_PER_YEAR as u128;

// ── Epochs ──────────────────────────────────────────────────────────────
/// An epoch is the chain's slow clock: the validator set changes only
/// at the start of one, a runtime upgrade only takes effect at the start of
/// one, and bonds unbond in whole epochs. 2,664 slots (about 3 hours at 4 s
/// slots). A vote key (height 10 at most, 1,024 slots) is shorter than an
/// epoch, so a seat rotates keys several times inside one; nothing breaks if
/// you change either one.
pub const SLOTS_PER_EPOCH: u64 = 2_664;

// ── Rewards (utility) ───────────────────────────────────────────────────
/// TESTNET: new coins created for every finalized slot, for each seat that
/// could vote, shared by the validators in proportion to the utility points
/// they earned that slot (see `rewards.rs`): 1 QWL. With the devnet's four
/// seats that is 4 QWL a slot. Testnet never halves.
pub const REWARD_PER_SEAT: u128 = COIN_UNIT;
/// Points for a vote that counted towards finality.
pub const POINTS_VOTE: u64 = 10;
/// Points for proposing a block that became final.
pub const POINTS_PROPOSE: u64 = 20;
/// Extra points to the proposer for each transaction that ran successfully.
pub const POINTS_PER_TX: u64 = 2;
/// Most transactions per block that earn the proposer points: with
/// `POINTS_PER_TX` that is at most `POINTS_PROPOSE` again. Only others'
/// transactions that paid a fee count. Padding a block is then worth little,
/// whoever pays for the padding (QW-12).
pub const MAX_SERVED_FOR_POINTS: u64 = 10;

// ── Domain strings (never reuse one for two jobs) ───────────────────────
pub(crate) const ADDRESS_DOMAIN: &str = "qwill/address/v0";
pub(crate) const CONTRACT_DOMAIN: &str = "qwill/contract/v0";
pub(crate) const CODE_DOMAIN: &str = "qwill/code/v0";
pub(crate) const RUNTIME_DOMAIN: &str = "qwill/runtime/v0";
pub(crate) const BLOCK_DOMAIN: &str = "qwill/block/v0";
/// A transaction's id: a hash of its encoded bytes (see `Tx::id`).
pub(crate) const TX_ID_DOMAIN: &str = "qwill/tx-id/v0";
/// v1: a vote now names its voter (v0 did not), see `block::vote_message`.
pub(crate) const VOTE_DOMAIN: &[u8] = b"qwill/vote/v1";
/// v1: signed for a chain (network and genesis id), not only a network (QW-11).
pub(crate) const TX_DOMAIN: &[u8] = b"qwill/tx/v1";
/// The same, for a transaction that names its prices (`FeeCaps`).
pub(crate) const TX_DOMAIN_V2: &[u8] = b"qwill/tx/v2";
/// v1: signed for a chain (network and genesis id, zero for founders) (QW-11).
pub(crate) const ANNOUNCE_DOMAIN: &[u8] = b"qwill/rotate/v1";

// ── Runtime upgrades ────────────────────────────────────────────────────
/// The largest runtime a proposal may carry.
pub const MAX_RUNTIME_LEN: usize = 256 * 1024;
/// Epochs between an upgrade reaching its approvals and the new runtime
/// taking over (it starts at an epoch's first slot). Time for every operator
/// to see it coming.
pub const UPGRADE_DELAY_EPOCHS: u64 = 1;
/// Epochs a proposal stays open for approvals before it lapses.
pub const UPGRADE_VOTE_EPOCHS: u64 = 2;
