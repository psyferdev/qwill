//! Starting fast: the node saves itself every `EVERY` slots, and starts from
//! its newest save plus the journal lines after it instead of replaying the
//! whole journal.
//!
//! ```text
//!   DIR/journal.log               every input, always (the record)
//!   DIR/snapshot.bin              the newest save: devnet, totals, journal position
//!   DIR/explorer.snapshot.db      the explorer index as it was at that save
//! ```
//!
//! Dev notes:
//! - **The journal stays the record.** A save is only a shortcut: it names
//!   how many journal lines it covers and a hash chained over them
//!   (`store::chain_prefix`), and is used only if the journal still starts
//!   with exactly those lines. Anything that does not fit (another journal,
//!   another version's index, a damaged file) is set aside with a note, and
//!   the node replays everything as before.
//! - **The chain inside is checked** against its state root when it is read
//!   (`Chain::from_snapshot`). The rest (validators' seeds, wallets) is the
//!   node's own and holds secrets: `snapshot.bin` is written readable by its
//!   owner only, like `secret.key`.
//! - **Written so a crash leaves the old save or the new one**: both files
//!   go to temporary names first and are renamed index first, then
//!   `snapshot.bin`. The index copy records the slot it was taken at, and a
//!   save whose index does not match is not used.
//! - **What is served** (`GET /api/snapshot`) is the chain part alone, made at
//!   the same moments, so anyone can start from it (`qwill snapshot`).

use super::explorer::{Explorer, Totals};
use super::store::chain_prefix;
use qwill_chain::{Config, Devnet, Hash, Input};
use std::fs;
use std::io::Write as _;
use std::path::Path;

/// Slots between saves.
pub const EVERY: u64 = 1_000;
pub const FILE: &str = "snapshot.bin";
pub const INDEX_FILE: &str = "explorer.snapshot.db";
const MAGIC: &[u8; 19] = b"qwill-node-save/1\0\0";

/// What `snapshot.bin` holds.
pub struct Saved {
    /// Journal inputs it covers, and their chained hash.
    pub inputs: u64,
    pub prefix: Hash,
    /// The chain's next slot when it was taken.
    pub slot: u64,
    pub played: u64,
    pub finalized: u64,
    pub skipped: u64,
    pub totals: Totals,
    /// `Devnet::save`.
    pub devnet: Vec<u8>,
}

impl Saved {
    fn encode(&self) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        for n in [
            self.inputs,
            self.slot,
            self.played,
            self.finalized,
            self.skipped,
            self.totals.next_seq,
            self.totals.txs_total,
            self.totals.txs_ok,
            self.totals.txs_failed,
        ] {
            out.extend_from_slice(&n.to_le_bytes());
        }
        out.extend_from_slice(&self.totals.fees_total.to_le_bytes());
        out.extend_from_slice(&self.totals.gas_total.to_le_bytes());
        out.extend_from_slice(&self.prefix);
        out.extend_from_slice(&self.devnet);
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let rest = bytes.strip_prefix(&MAGIC[..])?;
        let (numbers, rest) = rest.split_at_checked(9 * 8)?;
        let n = |i: usize| u64::from_le_bytes(numbers[i * 8..i * 8 + 8].try_into().unwrap());
        let (big, rest) = rest.split_at_checked(32)?;
        let (prefix, devnet) = rest.split_at_checked(32)?;
        Some(Self {
            inputs: n(0),
            slot: n(1),
            played: n(2),
            finalized: n(3),
            skipped: n(4),
            totals: Totals {
                next_seq: n(5),
                txs_total: n(6),
                txs_ok: n(7),
                txs_failed: n(8),
                fees_total: u128::from_le_bytes(big[..16].try_into().ok()?),
                gas_total: u128::from_le_bytes(big[16..].try_into().ok()?),
            },
            prefix: prefix.try_into().ok()?,
            devnet: devnet.to_vec(),
        })
    }
}

/// Writes a save: the index copy first, then `snapshot.bin`.
pub fn write(dir: &Path, saved: &Saved, explorer: &mut Explorer) -> Result<(), String> {
    let index_tmp = dir.join(format!("{INDEX_FILE}.tmp"));
    let file_tmp = dir.join(format!("{FILE}.tmp"));
    for stale in [&index_tmp, &file_tmp] {
        let _ = fs::remove_file(stale);
    }
    explorer.save_index(&index_tmp, saved.slot)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let fail = |e: std::io::Error| format!("could not write {}: {e}", file_tmp.display());
    let mut file = options.open(&file_tmp).map_err(fail)?;
    file.write_all(&saved.encode())
        .and_then(|()| file.sync_all())
        .map_err(fail)?;
    fs::rename(&index_tmp, dir.join(INDEX_FILE))
        .and_then(|()| fs::rename(&file_tmp, dir.join(FILE)))
        .map_err(|e| format!("could not put the snapshot in place: {e}"))
}

/// The newest save, if there is one that fits this journal: the devnet
/// resumed from it, the explorer with its index, and the save itself.
/// `Err` says why a save that exists was not used.
pub fn load(
    dir: &Path,
    config: &Config,
    inputs: &[Input],
) -> Result<Option<(Devnet, Explorer, Saved)>, String> {
    let path = dir.join(FILE);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("could not read {}: {e}", path.display())),
    };
    let saved = Saved::decode(&bytes).ok_or("it is damaged or from another version")?;
    let covered = usize::try_from(saved.inputs)
        .ok()
        .filter(|n| *n <= inputs.len())
        .ok_or("the journal is shorter than the save")?;
    let prefix = inputs[..covered].iter().fold(Hash::default(), |h, input| {
        chain_prefix(&h, &input.to_line())
    });
    if prefix != saved.prefix {
        return Err("it was made from another journal".into());
    }
    let net = Devnet::resume(config, &saved.devnet).map_err(|e| e.to_string())?;
    if net.chain().next_slot() != saved.slot {
        return Err("its chain is not at the slot it names".into());
    }
    let explorer = Explorer::resume(dir, &dir.join(INDEX_FILE), saved.slot, &saved.totals)?;
    Ok(Some((net, explorer, saved)))
}
