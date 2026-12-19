//! Snapshots: the whole chain state at one slot, in one file, checked
//! against the state root.
//!
//! ```text
//!   "qwill-snapshot/3"  network  genesis  next_slot  head  head_time  state_root
//!   pending slot · base fee · head votes · ledger · seats · vote keys · utility · runtime · upgrades
//!   · programs · contracts
//! ```
//!
//! Dev notes:
//! - **A snapshot proves itself only up to its root.** `Chain::from_snapshot`
//!   rebuilds every part, recomputes the state root and refuses the file if
//!   it differs from the root the file names. Whether that root is the
//!   chain's is a separate question: the block at `next_slot` names the
//!   root its parent left, so check the root against that block from a
//!   source you trust (`qwill snapshot fetch` does, or takes `--root`).
//! - **Built-in contracts' code is the node's own**, so a snapshot carries
//!   their storage but not their code. RISC-V programs and the runtime travel
//!   as ELF bytes and are loaded (and so checked) again.
//! - **What is not in it:** blocks, transactions and their results (the
//!   journal and the explorer index keep those), and anything a devnet holds
//!   for itself (its validators' secrets, wallets, the waiting transactions;
//!   see `Devnet::save`). A snapshot is public: it holds nothing secret.
//! - The format is canonical: maps in key order, each key once, so one state
//!   has one snapshot and two nodes can compare files by hash.

use crate::codec::Reader;
use crate::error::{Error, Result};
use crate::hash::Hash;
use crate::network::Network;

/// The first bytes of every snapshot.
pub const MAGIC: &[u8; 16] = b"qwill-snapshot/3";

/// What a snapshot says about itself (its header), read without rebuilding
/// anything: nothing here is checked yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotInfo {
    pub network: Network,
    pub genesis: Hash,
    /// The slot the next block fills: that block names `state_root`.
    pub next_slot: u64,
    pub head: Hash,
    pub head_time_ms: u64,
    pub state_root: Hash,
}

impl SnapshotInfo {
    /// Reads the header of a snapshot.
    pub fn peek(bytes: &[u8]) -> Result<Self> {
        Self::read(&mut Reader::new(bytes))
    }

    pub(crate) fn read(reader: &mut Reader) -> Result<Self> {
        if &reader.take_array::<16>("snapshot header")? != MAGIC {
            return Err(Error::BadSnapshot(
                "not a Qwill snapshot (or a newer format)".into(),
            ));
        }
        Ok(Self {
            network: Network::from_id(reader.byte("network")?)
                .ok_or(Error::Malformed("network"))?,
            genesis: reader.take_array::<32>("genesis")?,
            next_slot: reader.u64("next slot")?,
            head: reader.take_array::<32>("head")?,
            head_time_ms: reader.u64("head time")?,
            state_root: reader.take_array::<32>("state root")?,
        })
    }
}
