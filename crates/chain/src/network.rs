//! Which chain this is: the testnet or the mainnet, and what differs.
//!
//! | | Testnet | Mainnet |
//! |---|---|---|
//! | Initial supply | play money, no fixed total | exactly 100,000,000 QWL, made at genesis |
//! | Seat bond | 200 QWL | 47,304 QWL (a year of first-year pay) |
//! | Reward per seat per slot | 1 QWL, forever | 0.006 QWL, halving every 2 years |
//! | Faucet | yes (devnet only) | none |
//! | Fees | same rule on both | same rule on both |
//!
//! Dev notes:
//! - **Only these numbers differ.** Every other rule (fees, utility points,
//!   quorum, epochs, unbonding) is one set of constants in `settings.rs`, so a
//!   thing that works on the testnet works the same way on mainnet.
//! - **Signatures are for ONE chain** (`ChainId`: the network and the genesis
//!   id go into the signed bytes of transactions and key announcements), so
//!   nothing signed for the testnet, a rehearsal or an earlier reset replays
//!   on another chain (QW-11). Founder announcements are written into the
//!   genesis before its id exists, so they name the network and a zero
//!   genesis; a running chain refuses those. A vote names its block, which
//!   chains back to the genesis, so votes need no tag of their own.
//! - **`Params` is passed to the chain, never read from a global**, so tests
//!   and tools can run either network in one process.
//! - **Not built:** the mainnet cannot run across machines yet (there is no
//!   networking). `Network::Mainnet` today runs as a REHEARSAL on the
//!   single-process devnet, with public keys; never put value behind it.

use crate::settings::{
    MAINNET_HALVING_SLOTS, MAINNET_REWARD_PER_SEAT, MAINNET_SEAT_BOND, REWARD_PER_SEAT, SEAT_BOND,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Network {
    #[default]
    Testnet,
    Mainnet,
}

impl Network {
    /// `testnet` or `mainnet`: what people type and what the front end shows.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Testnet => "testnet",
            Self::Mainnet => "mainnet",
        }
    }

    /// The byte that goes into every signed transaction. Never reuse one.
    pub const fn id(self) -> u8 {
        match self {
            Self::Testnet => 1,
            Self::Mainnet => 2,
        }
    }

    /// The network with this `id`.
    pub const fn from_id(id: u8) -> Option<Self> {
        match id {
            1 => Some(Self::Testnet),
            2 => Some(Self::Mainnet),
            _ => None,
        }
    }

    /// Reads `testnet` or `mainnet`, in any case.
    pub fn parse(text: &str) -> Option<Self> {
        match text.to_ascii_lowercase().as_str() {
            "testnet" => Some(Self::Testnet),
            "mainnet" => Some(Self::Mainnet),
            _ => None,
        }
    }

    /// Whether a faucet may run here: testnet only.
    pub const fn has_faucet(self) -> bool {
        matches!(self, Self::Testnet)
    }

    /// The rules that differ.
    pub const fn params(self) -> Params {
        match self {
            Self::Testnet => Params {
                network: self,
                seat_bond: SEAT_BOND,
                reward_per_seat: REWARD_PER_SEAT,
                halving_slots: 0,
            },
            Self::Mainnet => Params {
                network: self,
                seat_bond: MAINNET_SEAT_BOND,
                reward_per_seat: MAINNET_REWARD_PER_SEAT,
                halving_slots: MAINNET_HALVING_SLOTS,
            },
        }
    }
}

/// The few numbers that differ between networks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Params {
    pub network: Network,
    /// Coins each seat locks (smallest units).
    pub seat_bond: u128,
    /// Coins created per slot for each seat that could vote, before halving.
    pub reward_per_seat: u128,
    /// Slots between halvings of the reward. `0` means it never halves.
    pub halving_slots: u64,
}

impl Params {
    /// What each seat's share of the pool is worth at `slot`, after halvings.
    pub const fn reward_per_seat_at(&self, slot: u64) -> u128 {
        if self.halving_slots == 0 {
            return self.reward_per_seat;
        }
        let halvings = slot / self.halving_slots;
        if halvings >= 128 {
            0
        } else {
            self.reward_per_seat >> halvings
        }
    }

    /// The coins created for a final block at `slot` when `seats` seats could
    /// vote. The seats that did not show up are counted: their share goes to
    /// the ones that did.
    pub const fn reward_pool(&self, slot: u64, seats: usize) -> u128 {
        self.reward_per_seat_at(slot) * seats as u128
    }
}

/// The chain a signature is for: its network and the id of the genesis it
/// started from (`Genesis::id`). Two chains of the same network, such as a
/// testnet before and after a reset, have different ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChainId {
    pub network: Network,
    pub genesis: crate::Hash,
}

impl ChainId {
    pub const fn new(network: Network, genesis: crate::Hash) -> Self {
        Self { network, genesis }
    }

    /// For a founder's announcement written into a genesis file, before the
    /// genesis (and so its id) exists. Only a genesis accepts these.
    pub const fn founding(network: Network) -> Self {
        Self {
            network,
            genesis: [0; 32],
        }
    }

    /// What goes into signed bytes: the network byte, then the genesis id.
    pub fn to_bytes(self) -> [u8; 33] {
        let mut out = [0; 33];
        out[0] = self.network.id();
        out[1..].copy_from_slice(&self.genesis);
        out
    }
}
